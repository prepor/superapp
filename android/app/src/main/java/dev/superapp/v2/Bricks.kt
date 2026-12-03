/**
 * Monochrome `PanelCard` (with quiet top-right `×` close button aligned with the eyebrow,
 * zero header bar) and native Compose renderers for all 6 Universal UI bricks:
 * `Header`, `ListView` (no checkboxes, `3dp` ink mark rail, IME filter + tags), `Meta`,
 * `Text`, `Feed`, and `Editor`. Uses a fast truncated miniature path when `interactive = false`.
 */
package dev.superapp.v2

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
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
    modifier: Modifier = Modifier,
) {
    val bg = if (isPreview) SuperappColors.SurfacePreview else SuperappColors.Surface
    val borderColor = when {
        isFocused -> SuperappColors.BorderFocused
        isPreview -> SuperappColors.BorderPreview
        else -> SuperappColors.Border
    }
    val borderWidth = if (isFocused) 1.5.dp else 1.dp
    val shape = RoundedCornerShape(SuperappDimens.CardCorner)
    val scrollState: ScrollState? = if (interactive) rememberScrollState() else null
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
            )
    ) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .then(if (scrollState != null) Modifier.verticalScroll(scrollState) else Modifier)
                .padding(horizontal = 16.dp, vertical = 14.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            for (brick in panel.bricks) {
                when (brick) {
                    is BrickDto.Header -> HeaderBrick(brick, interactive = interactive)
                    is BrickDto.ListView -> ListViewBrick(
                        panelId = panel.id,
                        model = brick.model,
                        isPanelFocused = isFocused,
                        isCoverMode = isCoverMode,
                        inSidebar = inSidebar,
                        interactive = interactive,
                        panelScrollState = scrollState,
                        store = store,
                    )
                    is BrickDto.Meta -> MetaBrick(
                        panelId = panel.id,
                        entries = brick.entries,
                        isCoverMode = isCoverMode,
                        inSidebar = inSidebar,
                        interactive = interactive,
                        store = store,
                    )
                    is BrickDto.Text -> TextBrick(brick.blocks, interactive = interactive)
                    is BrickDto.Feed -> FeedBrick(brick.entries, interactive = interactive)
                    is BrickDto.Editor -> EditorBrick(
                        panelId = panel.id,
                        editor = brick,
                        interactive = interactive,
                        store = store,
                    )
                }
            }
            Spacer(modifier = Modifier.height(8.dp))
        }

        // Whisper-quiet 1-tap panel close button in the empty top-right eyebrow corner (0dp added height, no header bar!)
        if (interactive) {
            val scrolled = (scrollState?.value ?: 0) > 6
            Box(
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .padding(top = 6.dp, end = 6.dp)
                    .size(34.dp)
                    .clip(CircleShape)
                    .background(if (scrolled) bg.copy(alpha = 0.92f) else Color.Transparent)
                    .then(
                        if (scrolled) {
                            Modifier.border(1.dp, SuperappColors.BorderSubtle, CircleShape)
                        } else {
                            Modifier
                        }
                    )
                    .clickable {
                        focusManager?.clearFocus()
                        keyboardController?.hide()
                        haptics?.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        store.closePanel(panel.id)
                    },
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
}

// =============================================================================
// 1. Header Brick (Windows Phone light display typography + eyebrow + stats)
// =============================================================================

@Composable
private fun HeaderBrick(header: BrickDto.Header, interactive: Boolean) {
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        if (!header.eyebrow.isNullOrBlank()) {
            Text(
                text = header.eyebrow.uppercase(),
                color = SuperappColors.InkMuted,
                fontSize = 10.5.sp,
                fontWeight = FontWeight.SemiBold,
                letterSpacing = 0.9.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = if (interactive) Modifier.padding(end = 30.dp) else Modifier,
            )
        }
        Text(
            text = header.title,
            color = SuperappColors.Ink,
            fontSize = 30.sp,
            lineHeight = 34.sp,
            fontWeight = FontWeight.Light,
            letterSpacing = (-0.6).sp,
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
                        if (stat.tone == "signal") {
                            Box(
                                modifier = Modifier
                                    .size(6.dp)
                                    .clip(CircleShape)
                                    .background(SuperappColors.Signal)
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

// =============================================================================
// 2. ListView Brick (Filter, @tag Autocomplete, No-Checkbox 3dp Ink Rail Marks)
// =============================================================================

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun ListViewBrick(
    panelId: Long,
    model: ListViewModelDto,
    isPanelFocused: Boolean,
    isCoverMode: Boolean,
    inSidebar: Boolean,
    interactive: Boolean,
    panelScrollState: ScrollState?,
    store: CoreStore,
) {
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
                Text(
                    text = "${model.matchedCount}/${model.totalCount}",
                    fontFamily = SuperappColors.Mono,
                    fontSize = 11.sp,
                    color = SuperappColors.InkMuted,
                )
            }
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                for (row in model.rows.take(5)) {
                    ListRowItem(
                        row = row,
                        hasColumns = model.columns.isNotEmpty(),
                        interactive = false,
                        onTap = {},
                        onLongPress = {},
                    )
                }
            }
        }
        return
    }

    val haptics = LocalHapticFeedback.current
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    val focusRequester = remember(panelId) { FocusRequester() }
    var textFieldValue by remember(panelId) {
        mutableStateOf(TextFieldValue(model.filterText, TextRange(model.filterText.length)))
    }
    var hasLocalFocus by remember(panelId) { mutableStateOf(false) }

    // Keep cursor at end whenever Rust updates filterText externally (e.g. tapping @tag chip or Clear).
    if (textFieldValue.text != model.filterText) {
        textFieldValue = TextFieldValue(model.filterText, TextRange(model.filterText.length))
    }

    // Bridge Rust `filterFocused` -> Compose FocusRequester + Android soft keyboard!
    // Tapping the "Filter" action in the bottom bar focuses the field, scrolls to top, and opens IME.
    LaunchedEffect(panelId, filterActive) {
        if (filterActive) {
            panelScrollState?.animateScrollTo(0)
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
        modifier = Modifier.fillMaxWidth(),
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
                    store.focusListFilter(panelId, true)
                    runCatching { focusRequester.requestFocus() }
                    keyboardController?.show()
                }
                .padding(horizontal = 12.dp, vertical = 8.dp),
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
                        if (next.text != model.filterText) {
                            store.setListFilter(panelId, next.text)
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
                            store.focusListFilter(panelId, false)
                        },
                    ),
                    modifier = Modifier
                        .fillMaxWidth()
                        .focusRequester(focusRequester)
                        .onFocusChanged { fs ->
                            val prev = hasLocalFocus
                            hasLocalFocus = fs.isFocused
                            if (fs.isFocused && !model.filterFocused) {
                                store.focusListFilter(panelId, true)
                            } else if (!fs.isFocused && prev && model.filterFocused) {
                                store.focusListFilter(panelId, false)
                            }
                        },
                )
            }
            if (model.filterText.isNotEmpty() || filterActive) {
                Box(
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .background(SuperappColors.CursorBg)
                        .clickable {
                            focusManager.clearFocus()
                            keyboardController?.hide()
                            store.clearListFilter(panelId)
                        }
                        .padding(horizontal = 7.dp, vertical = 3.dp),
                ) {
                    Text(
                        text = "×",
                        color = SuperappColors.Ink,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
            Text(
                text = "${model.matchedCount}/${model.totalCount}",
                fontFamily = SuperappColors.Mono,
                fontSize = 11.sp,
                color = SuperappColors.InkMuted,
            )
        }

        // Quick-insert @tag chips ONLY while this panel's filter is actively focused!
        if (filterActive && model.availableTags.isNotEmpty() && model.autocomplete.isEmpty()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                for (tag in model.availableTags) {
                    Box(
                        modifier = Modifier
                            .clip(RoundedCornerShape(6.dp))
                            .background(SuperappColors.TagBg)
                            .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(6.dp))
                            .clickable { store.insertListTag(panelId, tag) }
                            .padding(horizontal = 9.dp, vertical = 5.dp),
                    ) {
                        Text(
                            text = tag,
                            fontFamily = SuperappColors.Mono,
                            fontSize = 11.sp,
                            color = SuperappColors.InkSecondary,
                        )
                    }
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
                            .clickable { store.applyAutocomplete(panelId, idx) }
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

        // Selection banner (appears whenever rows are marked — zero checkboxes!)
        if (model.markedCount > 0) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(SuperappColors.Ink)
                    .padding(horizontal = 12.dp, vertical = 7.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "${model.markedCount} marked · tap rows to toggle",
                    color = SuperappColors.InkInverse,
                    fontSize = 11.5.sp,
                    fontWeight = FontWeight.Medium,
                )
                if (interactive) {
                    Text(
                        text = "Clear",
                        color = SuperappColors.InkInverse,
                        fontSize = 11.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        modifier = Modifier
                            .clip(RoundedCornerShape(5.dp))
                            .background(SuperappColors.InkInverse.copy(alpha = 0.18f))
                            .clickable { store.clearListMarks(panelId) }
                            .padding(horizontal = 8.dp, vertical = 3.dp),
                    )
                }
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
                    if (interactive) {
                        Text(
                            text = "Clear all",
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Medium,
                            color = SuperappColors.Ink,
                            modifier = Modifier.clickable { store.clearListMarks(panelId) },
                        )
                    }
                }
                for (hm in model.hiddenMarked) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .then(
                                if (interactive) {
                                    Modifier.clickable { store.toggleListMark(panelId, hm.key) }
                                } else {
                                    Modifier
                                }
                            )
                            .padding(vertical = 2.dp),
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
        }

        // Optional multi-column table header (for SQL query results)
        if (model.columns.isNotEmpty()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 10.dp, vertical = 2.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                for (col in model.columns) {
                    Text(
                        text = col.uppercase(),
                        fontFamily = SuperappColors.Mono,
                        fontSize = 10.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = SuperappColors.InkMuted,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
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
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                for (row in model.rows) {
                    ListRowItem(
                        row = row,
                        hasColumns = model.columns.isNotEmpty(),
                        interactive = interactive,
                        onTap = {
                            if (filterActive || hasLocalFocus) {
                                focusManager.clearFocus()
                                keyboardController?.hide()
                            }
                            if (model.markedCount > 0) {
                                store.toggleListMark(panelId, row.key)
                            } else {
                                // On Cover screen (1x4u) or inside Sidebar: tap navigates straight to child.
                                // On Inner screen (2x4u): first tap updates right 4u Preview; tapping cursor row promotes!
                                val openFocused = isCoverMode || inSidebar || row.isCursor
                                store.tapListRow(panelId, row.key, openFocused)
                            }
                        },
                        onLongPress = {
                            if (filterActive || hasLocalFocus) {
                                focusManager.clearFocus()
                                keyboardController?.hide()
                                store.focusListFilter(panelId, false)
                            }
                            haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                            store.toggleListMark(panelId, row.key)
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
    hasColumns: Boolean,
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
            .height(IntrinsicSize.Min)
            .clip(shape)
            .background(bg)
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
            .padding(end = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // 3dp solid monochrome ink rail for multi-selection (ZERO checkboxes!)
        Box(
            modifier = Modifier
                .width(3.dp)
                .fillMaxHeight()
                .padding(vertical = 4.dp)
                .background(
                    if (row.isMarked) SuperappColors.Ink else Color.Transparent,
                    RoundedCornerShape(2.dp),
                )
        )
        Spacer(modifier = Modifier.width(9.dp))

        if (hasColumns && row.cells.isNotEmpty()) {
            Row(
                modifier = Modifier
                    .weight(1f)
                    .padding(vertical = 10.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                for (cell in row.cells) {
                    Text(
                        text = cell,
                        fontFamily = SuperappColors.Mono,
                        fontSize = 11.5.sp,
                        color = SuperappColors.Ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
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
                                .background(SuperappColors.Signal)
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
                    if (row.starred) {
                        Text(
                            text = "★",
                            fontSize = 11.sp,
                            color = SuperappColors.Ink,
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

// =============================================================================
// 3. Meta Brick (Key/Value card with touch-friendly navigable links)
// =============================================================================

@Composable
private fun MetaBrick(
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
private fun TextBrick(blocks: List<TextBlockDto>, interactive: Boolean) {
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
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(IntrinsicSize.Min)
                                .padding(vertical = 2.dp),
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            Box(
                                modifier = Modifier
                                    .width(3.dp)
                                    .fillMaxHeight()
                                    .background(SuperappColors.Ink, RoundedCornerShape(2.dp))
                            )
                            Text(
                                text = blk.content,
                                color = SuperappColors.InkSecondary,
                                fontSize = 13.5.sp,
                                lineHeight = 20.sp,
                                modifier = Modifier.weight(1f),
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
                                )
                        ) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 12.dp, vertical = 7.dp),
                                horizontalArrangement = Arrangement.SpaceBetween,
                            ) {
                                Text(
                                    text = (blk.caption ?: blk.language ?: "CODE").uppercase(),
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 10.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = SuperappColors.InkMuted,
                                )
                                if (blk.language != null && blk.caption != null) {
                                    Text(
                                        text = blk.language.uppercase(),
                                        fontFamily = SuperappColors.Mono,
                                        fontSize = 10.sp,
                                        color = SuperappColors.InkMuted,
                                    )
                                }
                            }
                            Box(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(1.dp)
                                    .background(SuperappColors.BorderSubtle)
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
private fun FeedBrick(entries: List<FeedEntryDto>, interactive: Boolean) {
    val visibleEntries = if (interactive) entries else entries.take(3)
    val content: @Composable () -> Unit = {
        Column(
            modifier = Modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            for (entry in visibleEntries) {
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
                        horizontalArrangement = Arrangement.SpaceBetween,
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

    if (interactive) {
        SelectionContainer { content() }
    } else {
        content()
    }
}

// =============================================================================
// 6. Editor Brick (Native Android IME + Panel-Local Undo / Redo pills)
// =============================================================================

@Composable
private fun EditorBrick(
    panelId: Long,
    editor: BrickDto.Editor,
    interactive: Boolean,
    store: CoreStore,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(SuperappDimens.InnerCardCorner))
            .background(SuperappColors.InsetBg)
            .border(1.dp, SuperappColors.Border, RoundedCornerShape(SuperappDimens.InnerCardCorner))
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = editor.label.uppercase(),
                fontFamily = SuperappColors.Mono,
                fontSize = 10.sp,
                fontWeight = FontWeight.SemiBold,
                color = SuperappColors.InkMuted,
            )
            if (interactive) {
                Row(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    SmallEditorPill(
                        label = "Undo",
                        enabled = editor.canUndo,
                        onClick = {
                            store.focusPanel(panelId)
                            store.localUndo()
                        },
                    )
                    SmallEditorPill(
                        label = "Redo",
                        enabled = editor.canRedo,
                        onClick = {
                            store.focusPanel(panelId)
                            store.localRedo()
                        },
                    )
                }
            }
        }

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 160.dp)
                .clip(RoundedCornerShape(8.dp))
                .background(SuperappColors.Surface)
                .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(8.dp))
                .padding(12.dp),
        ) {
            if (editor.content.isEmpty()) {
                Text(
                    text = editor.placeholder,
                    color = SuperappColors.InkMuted,
                    fontSize = 14.sp,
                )
            }
            if (interactive) {
                BasicTextField(
                    value = editor.content,
                    onValueChange = { next ->
                        store.focusPanel(panelId)
                        store.editFocusedText(next)
                    },
                    textStyle = TextStyle(
                        color = SuperappColors.Ink,
                        fontSize = 14.sp,
                        lineHeight = 21.sp,
                        fontFamily = SuperappColors.Sans,
                    ),
                    cursorBrush = SolidColor(SuperappColors.Ink),
                    modifier = Modifier.fillMaxWidth(),
                )
            } else {
                Text(
                    text = editor.content,
                    color = SuperappColors.Ink,
                    fontSize = 14.sp,
                    lineHeight = 21.sp,
                )
            }
        }

        Text(
            text = editor.status,
            fontFamily = SuperappColors.Mono,
            fontSize = 10.5.sp,
            color = SuperappColors.InkMuted,
        )
    }
}

@Composable
private fun SmallEditorPill(label: String, enabled: Boolean, onClick: () -> Unit) {
    val shape = RoundedCornerShape(6.dp)
    Box(
        modifier = Modifier
            .clip(shape)
            .background(if (enabled) SuperappColors.Surface else Color.Transparent)
            .border(
                1.dp,
                if (enabled) SuperappColors.Border else SuperappColors.BorderSubtle,
                shape,
            )
            .then(if (enabled) Modifier.clickable(onClick = onClick) else Modifier)
            .padding(horizontal = 9.dp, vertical = 4.dp),
    ) {
        Text(
            text = label,
            fontFamily = SuperappColors.Mono,
            fontSize = 10.5.sp,
            fontWeight = FontWeight.Medium,
            color = if (enabled) SuperappColors.Ink else SuperappColors.InkMuted.copy(alpha = 0.5f),
        )
    }
}
