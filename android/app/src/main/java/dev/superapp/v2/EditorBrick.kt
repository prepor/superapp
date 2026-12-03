/**
 * `EditorBrick` renderer with IME-safe buffered `TextFieldValue` and atomic
 * panel-local Undo / Redo dispatch (`editPanelText`, `localUndoPanel`, `localRedoPanel`).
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
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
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
    isEditable: Boolean,
    interactive: Boolean,
    store: CoreStore,
) {
    var fieldValue by remember(panelId) {
        mutableStateOf(TextFieldValue(editor.content, TextRange(editor.content.length)))
    }

    // Reconcile external updates (e.g. panel-local Undo/Redo, Send locking the draft, or
    // rejected edits) without disturbing IME composition when text matches what we dispatched.
    LaunchedEffect(panelId, editor.content, isEditable) {
        if (fieldValue.text != editor.content) {
            val clampedCursor = fieldValue.selection.end.coerceIn(0, editor.content.length)
            fieldValue = TextFieldValue(editor.content, TextRange(clampedCursor))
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
            if (interactive && isEditable) {
                Row(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    SmallEditorPill(
                        label = "Undo",
                        enabled = editor.canUndo,
                        onClick = { store.localUndoPanel(panelId) },
                    )
                    SmallEditorPill(
                        label = "Redo",
                        enabled = editor.canRedo,
                        onClick = { store.localRedoPanel(panelId) },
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
            if (interactive && isEditable) {
                BasicTextField(
                    value = fieldValue,
                    onValueChange = { next ->
                        fieldValue = next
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
                    modifier = Modifier.fillMaxWidth(),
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
            .padding(horizontal = 9.dp, vertical = 5.dp),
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
