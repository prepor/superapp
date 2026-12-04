/**
 * `EditorBrick` renderer with IME-safe buffered `TextFieldValue` (`editPanelText`).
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
import androidx.compose.foundation.text.BasicTextField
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
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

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
    val scrollStore = LocalPanelScrollStore.current
    val keyboardController = if (interactive) LocalSoftwareKeyboardController.current else null
    val focusRequester = remember(panelId) { FocusRequester() }
    var fieldValue by remember(panelId) {
        mutableStateOf(scrollStore.textFieldValueFor(panelId, "editor", editor.content))
    }
    var hasLocalFocus by remember(panelId) { mutableStateOf(false) }

    // Reconcile external updates (e.g. panel-local Undo/Redo, Send locking the draft, or
    // rejected edits) without disturbing IME composition when text matches what we dispatched.
    LaunchedEffect(panelId, editor.content, isEditable) {
        if (fieldValue.text != editor.content) {
            val clampedCursor = fieldValue.selection.end.coerceIn(0, editor.content.length)
            val next = TextFieldValue(editor.content, TextRange(clampedCursor))
            fieldValue = next
            scrollStore.updateTextFieldValue(panelId, "editor", next)
        }
    }

    LaunchedEffect(panelId, interactive, isPanelFocused, isEditable) {
        if (interactive && isPanelFocused && isEditable && scrollStore.isInputFocused(panelId, "editor")) {
            runCatching { focusRequester.requestFocus() }
            keyboardController?.show()
        }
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
            if (interactive && isEditable) {
                BasicTextField(
                    value = fieldValue,
                    onValueChange = { next ->
                        fieldValue = next
                        scrollStore.updateTextFieldValue(panelId, "editor", next)
                        if (next.text != editor.content) {
                            store.editPanelText(panelId, next.text)
                        }
                    },
                    textStyle = TextStyle(
                        color = SuperappColors.Ink,
                        fontSize = 14.sp,
                        lineHeight = 21.sp,
                        fontFamily = SuperappColors.Sans,
                    ),
                    cursorBrush = SolidColor(SuperappColors.Ink),
                    modifier = Modifier
                        .fillMaxWidth()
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
            } else if (interactive) {
                SelectionContainer {
                    Text(
                        text = editor.content,
                        color = SuperappColors.InkSecondary,
                        fontSize = 14.sp,
                        lineHeight = 21.sp,
                    )
                }
            } else {
                Text(
                    text = editor.content,
                    color = SuperappColors.Ink,
                    fontSize = 14.sp,
                    lineHeight = 21.sp,
                )
            }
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
