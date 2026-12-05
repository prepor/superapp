/**
 * `EditorBrick` renderer with IME-safe buffered `TextFieldValue` (`editPanelText`),
 * borderless `Document` mode for Notes, card mode for Mail drafts, and monochrome
 * CommonMark source styling (`VisualTransformation` with `OffsetMapping.Identity`).
 */
package dev.superapp.v2

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.OffsetMapping
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.input.TransformedText
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * Pure UTF-16 span projector for CodeMirror-style monochrome Markdown source styling.
 * Never throws on stale or out-of-range spans while IME composition is ahead by 1 frame.
 */
internal fun buildMarkdownSourceAnnotatedString(
    text: String,
    spans: List<SourceStyleSpanDto>,
): AnnotatedString = buildMarkdownSourceTransformedText(text, spans).text

private const val TAB_STOP_COLS = 4

/**
 * Single-pass O(N) visual transformation projecting CommonMark monochrome source spans AND
 * expanding literal `\t` characters to 4-column visual tab stops with exact bidirectional
 * [OffsetMapping] (matching macOS GPUI parity).
 */
internal fun buildMarkdownSourceTransformedText(
    raw: String,
    spans: List<SourceStyleSpanDto>,
): TransformedText {
    if (raw.isEmpty()) {
        return TransformedText(AnnotatedString(""), OffsetMapping.Identity)
    }
    if (!raw.contains('\t')) {
        if (spans.isEmpty()) {
            return TransformedText(AnnotatedString(raw), OffsetMapping.Identity)
        }
        val len = raw.length
        val annotated = buildAnnotatedString {
            append(raw)
            for (span in spans) {
                if (!span.bold && !span.italic && !span.dim) continue
                val start = span.start.coerceIn(0, len)
                val end = span.end.coerceIn(start, len)
                if (start >= end) continue
                addStyle(
                    style = SpanStyle(
                        fontWeight = if (span.bold) FontWeight.Bold else null,
                        fontStyle = if (span.italic) FontStyle.Italic else null,
                        color = if (span.dim) SuperappColors.InkSecondary else androidx.compose.ui.graphics.Color.Unspecified,
                    ),
                    start = start,
                    end = end,
                )
            }
        }
        return TransformedText(annotated, OffsetMapping.Identity)
    }

    val rawLen = raw.length
    val origToTrans = IntArray(rawLen + 1)
    val sb = StringBuilder(rawLen + 16)
    var col = 0
    for (i in 0 until rawLen) {
        origToTrans[i] = sb.length
        val ch = raw[i]
        when (ch) {
            '\t' -> {
                val spaces = TAB_STOP_COLS - (col % TAB_STOP_COLS)
                repeat(spaces) { sb.append(' ') }
                col += spaces
            }
            '\n' -> {
                sb.append('\n')
                col = 0
            }
            else -> {
                sb.append(ch)
                if (!Character.isLowSurrogate(ch)) {
                    col += 1
                }
            }
        }
    }
    origToTrans[rawLen] = sb.length
    val expanded = sb.toString()
    val expandedLen = expanded.length
    val transToOrig = IntArray(expandedLen + 1)
    for (i in 0 until rawLen) {
        val tStart = origToTrans[i]
        val tEnd = origToTrans[i + 1]
        if (raw[i] == '\t') {
            val mid = (tEnd - tStart + 1) / 2
            for (t in tStart until tEnd) {
                transToOrig[t] = if (t - tStart < mid) i else i + 1
            }
        } else {
            transToOrig[tStart] = i
        }
    }
    transToOrig[expandedLen] = rawLen

    val annotated = buildAnnotatedString {
        append(expanded)
        for (span in spans) {
            if (!span.bold && !span.italic && !span.dim) continue
            val rawStart = span.start.coerceIn(0, rawLen)
            val rawEnd = span.end.coerceIn(rawStart, rawLen)
            val start = origToTrans[rawStart]
            val end = origToTrans[rawEnd]
            if (start >= end) continue
            addStyle(
                style = SpanStyle(
                    fontWeight = if (span.bold) FontWeight.Bold else null,
                    fontStyle = if (span.italic) FontStyle.Italic else null,
                    color = if (span.dim) SuperappColors.InkSecondary else androidx.compose.ui.graphics.Color.Unspecified,
                ),
                start = start,
                end = end,
            )
        }
    }
    val mapping = object : OffsetMapping {
        override fun originalToTransformed(offset: Int): Int =
            origToTrans[offset.coerceIn(0, rawLen)]

        override fun transformedToOriginal(offset: Int): Int =
            transToOrig[offset.coerceIn(0, expandedLen)]
    }
    return TransformedText(annotated, mapping)
}

private class MarkdownSourceVisualTransformation(
    private val spans: List<SourceStyleSpanDto>,
) : VisualTransformation {
    override fun filter(text: AnnotatedString): TransformedText =
        buildMarkdownSourceTransformedText(text.text, spans)

    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is MarkdownSourceVisualTransformation) return false
        return spans == other.spans
    }

    override fun hashCode(): Int = spans.hashCode()
}

@Composable
private fun EditorErrorBanner(message: String) {
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(7.dp))
            .background(SuperappColors.AlertSoft)
            .border(1.dp, SuperappColors.Alert, RoundedCornerShape(7.dp))
            .padding(horizontal = 11.dp, vertical = 8.dp),
    ) {
        Text(
            text = message,
            color = SuperappColors.Alert,
            fontSize = 12.sp,
            lineHeight = 17.sp,
        )
    }
}

@Composable
internal fun EditorBrick(
    panelId: Long,
    editor: BrickDto.Editor,
    isPanelFocused: Boolean,
    inSidebar: Boolean,
    isFullscreen: Boolean,
    isEditable: Boolean,
    interactive: Boolean,
    store: CoreStore,
) {
    val canEdit = interactive && isEditable && !editor.readOnly
    val isDocument = editor.presentation == "document"
    val scrollStore = LocalPanelScrollStore.current
    val keyboardController = if (interactive) LocalSoftwareKeyboardController.current else null
    val focusRequester = remember(panelId) { FocusRequester() }
    var fieldValue by remember(panelId) {
        mutableStateOf(scrollStore.textFieldValueFor(panelId, "editor", editor.content))
    }
    var hasLocalFocus by remember(panelId) { mutableStateOf(false) }
    var autoFocusedNewNote by remember(panelId) { mutableStateOf(false) }

    // Reconcile external updates (e.g. panel-local Undo/Redo, Agent live edit, Send locking draft,
    // or initial workspace-restored cursor) and apply exact UTF-16 selection once per epoch
    // strictly after core emits loaded selection offsets (never consuming during loading).
    LaunchedEffect(
        panelId,
        editor.content,
        editor.restoredSelectionEpoch,
        editor.restoredSelectionStart,
        editor.restoredSelectionEnd,
        canEdit,
    ) {
        val selStart = editor.restoredSelectionStart
        val selEnd = editor.restoredSelectionEnd
        val epochChanged = if (selStart != null && selEnd != null) {
            scrollStore.consumeEditorRestoreEpoch(panelId, editor.restoredSelectionEpoch)
        } else {
            false
        }
        if (fieldValue.text != editor.content || epochChanged) {
            val len = editor.content.length
            val nextRange = if (epochChanged && selStart != null && selEnd != null) {
                TextRange(
                    selStart.coerceIn(0, len),
                    selEnd.coerceIn(0, len),
                )
            } else {
                TextRange(fieldValue.selection.end.coerceIn(0, len))
            }
            val next = TextFieldValue(editor.content, nextRange)
            fieldValue = next
            scrollStore.updateTextFieldValue(panelId, "editor", next)
        }
    }

    LaunchedEffect(panelId, interactive, isPanelFocused, canEdit) {
        if (canEdit && isPanelFocused && scrollStore.isInputFocused(panelId, "editor")) {
            runCatching { focusRequester.requestFocus() }
            keyboardController?.show()
        } else if (
            isDocument &&
            canEdit &&
            isPanelFocused &&
            editor.content.isEmpty() &&
            !autoFocusedNewNote
        ) {
            autoFocusedNewNote = true
            scrollStore.setInputFocused(panelId, "editor")
            runCatching { focusRequester.requestFocus() }
            keyboardController?.show()
        }
    }

    val visualTransformation = remember(isDocument, editor.styleSpans) {
        if (!isDocument && editor.styleSpans.isEmpty()) {
            VisualTransformation.None
        } else {
            MarkdownSourceVisualTransformation(editor.styleSpans)
        }
    }

    val textStyle = TextStyle(
        color = if (!canEdit && editor.readOnly) SuperappColors.InkSecondary else SuperappColors.Ink,
        fontSize = if (isDocument) 13.5.sp else 14.sp,
        lineHeight = if (isDocument) 22.sp else 21.sp,
        fontFamily = if (isDocument) SuperappColors.Mono else SuperappColors.Sans,
    )

    val editorSurface: @Composable () -> Unit = {
        if (fieldValue.text.isEmpty() && canEdit) {
            Text(
                text = editor.placeholder,
                color = SuperappColors.InkMuted,
                fontFamily = textStyle.fontFamily,
                fontSize = textStyle.fontSize,
                lineHeight = textStyle.lineHeight,
            )
        } else if (editor.content.isEmpty() && !canEdit) {
            Text(
                text = editor.placeholder,
                color = SuperappColors.InkMuted,
                fontFamily = textStyle.fontFamily,
                fontSize = textStyle.fontSize,
                lineHeight = textStyle.lineHeight,
            )
        }
        if (canEdit) {
            BasicTextField(
                value = fieldValue,
                onValueChange = { next ->
                    val prev = fieldValue
                    fieldValue = next
                    scrollStore.updateTextFieldValue(panelId, "editor", next)
                    if (next.text != editor.content) {
                        store.editPanelText(
                            panelId = panelId,
                            text = next.text,
                            selectionStart = next.selection.start,
                            selectionEnd = next.selection.end,
                            beforeSelectionStart = prev.selection.start,
                            beforeSelectionEnd = prev.selection.end,
                        )
                    }
                },
                textStyle = textStyle,
                cursorBrush = SolidColor(SuperappColors.Ink),
                visualTransformation = visualTransformation,
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Default),
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = if (isDocument) 240.dp else 140.dp)
                    .focusRequester(focusRequester)
                    .onFocusChanged { fs ->
                        val prev = hasLocalFocus
                        hasLocalFocus = fs.isFocused
                        if (fs.isFocused) {
                            scrollStore.setInputFocused(panelId, "editor")
                        } else if (
                            prev &&
                            !scrollStore.isPanelRemounting(
                                store.snapshot.value,
                                panelId,
                                inSidebar,
                                isFullscreen,
                            )
                        ) {
                            scrollStore.clearInputFocusIfMatches(panelId, "editor")
                        }
                    },
            )
        } else if (interactive && editor.content.isNotEmpty()) {
            val annotated = remember(editor.content, editor.styleSpans) {
                buildMarkdownSourceAnnotatedString(editor.content, editor.styleSpans)
            }
            SelectionContainer {
                BasicText(
                    text = annotated,
                    style = textStyle.copy(color = SuperappColors.InkSecondary),
                )
            }
        } else if (editor.content.isNotEmpty()) {
            val annotated = remember(editor.content, editor.styleSpans) {
                buildMarkdownSourceAnnotatedString(editor.content, editor.styleSpans)
            }
            BasicText(
                text = annotated,
                style = textStyle,
            )
        }
    }

    if (isDocument) {
        Column(
            modifier = Modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            editor.error?.let { err ->
                EditorErrorBanner(err)
            }
            if (editor.status.isNotEmpty()) {
                Box(modifier = Modifier.fillMaxWidth()) {
                    Text(
                        text = editor.status,
                        fontFamily = SuperappColors.Mono,
                        fontSize = 10.5.sp,
                        color = SuperappColors.InkMuted,
                    )
                }
            }
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 240.dp),
            ) {
                editorSurface()
            }
        }
        return
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(SuperappDimens.InnerCardCorner))
            .background(SuperappColors.InsetBg)
            .border(1.dp, SuperappColors.Border, RoundedCornerShape(SuperappDimens.InnerCardCorner))
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(
            text = editor.label.uppercase(),
            fontFamily = SuperappColors.Mono,
            fontSize = 10.sp,
            fontWeight = FontWeight.SemiBold,
            color = SuperappColors.InkMuted,
        )

        editor.error?.let { err ->
            EditorErrorBanner(err)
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
            editorSurface()
        }

        if (editor.status.isNotEmpty()) {
            Text(
                text = editor.status,
                fontFamily = SuperappColors.Mono,
                fontSize = 10.5.sp,
                color = SuperappColors.InkMuted,
            )
        }
    }
}
