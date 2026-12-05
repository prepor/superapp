/**
 * Native Jetpack Compose renderer for `BrickDto.Form` (`From` alias selector pills,
 * editable `To`/`Cc`/`Subject`/token `TextLine` fields with autocomplete chips,
 * and `AttachmentList` chips with `+ Attach` SAF picker and `×` remove).
 */
package dev.superapp.v2

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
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
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun FormBrick(
    panelId: Long,
    fields: List<FormFieldDto>,
    isPanelFocused: Boolean,
    inSidebar: Boolean,
    isFullscreen: Boolean,
    interactive: Boolean,
    store: CoreStore,
) {
    val scrollStore = LocalPanelScrollStore.current
    val keyboardController = if (interactive) LocalSoftwareKeyboardController.current else null
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(SuperappDimens.InnerCardCorner))
            .background(SuperappColors.InsetBg)
            .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(SuperappDimens.InnerCardCorner))
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        for (field in fields) {
            when (field) {
                is FormFieldDto.Select -> {
                    Column(
                        modifier = Modifier.fillMaxWidth(),
                        verticalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        Text(
                            text = field.label,
                            fontFamily = SuperappColors.Mono,
                            fontSize = 10.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = SuperappColors.InkMuted,
                        )
                        FlowRow(
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            for (opt in field.options) {
                                val selected = opt.value == field.selectedValue
                                val shape = RoundedCornerShape(7.dp)
                                val label = if (opt.detail != null) "${opt.label} · ${opt.detail}" else opt.label
                                Box(
                                    modifier = Modifier
                                        .clip(shape)
                                        .background(if (selected) SuperappColors.Ink else SuperappColors.Surface)
                                        .border(
                                            1.dp,
                                            if (selected) SuperappColors.Ink else SuperappColors.Border,
                                            shape,
                                        )
                                        .then(
                                            if (interactive) {
                                                Modifier.clickable {
                                                    store.selectFormOption(panelId, field.id, opt.value)
                                                }
                                            } else {
                                                Modifier
                                            }
                                        )
                                        .padding(horizontal = 10.dp, vertical = 6.dp),
                                ) {
                                    Text(
                                        text = label,
                                        fontSize = 12.sp,
                                        fontWeight = if (selected) FontWeight.Medium else FontWeight.Normal,
                                        color = if (selected) SuperappColors.InkInverse else SuperappColors.Ink,
                                    )
                                }
                            }
                        }
                    }
                }
                is FormFieldDto.TextLine -> {
                    val fieldKey = "form:${field.id}"
                    val focusRequester = remember(panelId, field.id) { FocusRequester() }
                    var fieldValue by remember(panelId, field.id) {
                        mutableStateOf(
                            if (field.secret) {
                                TextFieldValue("")
                            } else {
                                scrollStore.textFieldValueFor(panelId, fieldKey, field.value)
                            },
                        )
                    }
                    var focused by remember(panelId, field.id) { mutableStateOf(false) }

                    LaunchedEffect(field.value) {
                        if (field.secret) {
                            // For masked vault-backed secret fields (`system.sync`), Rust echoes
                            // bullet placeholders ("•••") and NEVER echoes raw secrets. Only clear
                            // `fieldValue` when Rust explicitly resets the field to empty on submit!
                            if (field.value.isEmpty() && fieldValue.text.isNotEmpty()) {
                                fieldValue = TextFieldValue("")
                            }
                        } else if (field.value != fieldValue.text) {
                            val clamped = fieldValue.selection.end.coerceIn(0, field.value.length)
                            val next = TextFieldValue(field.value, TextRange(clamped))
                            fieldValue = next
                            scrollStore.updateTextFieldValue(panelId, fieldKey, next)
                        }
                    }

                    LaunchedEffect(panelId, field.id, interactive, isPanelFocused, field.readOnly) {
                        if (interactive && isPanelFocused && !field.readOnly && scrollStore.isInputFocused(panelId, fieldKey)) {
                            runCatching { focusRequester.requestFocus() }
                            keyboardController?.show()
                        }
                    }

                    val matchingSuggestions = remember(fieldValue.text, focused, field.suggestions) {
                        if (!focused || field.suggestions.isEmpty()) {
                            emptyList()
                        } else {
                            val tail = fieldValue.text.substringAfterLast(',').trim().removePrefix("?").lowercase()
                            if (tail.isEmpty()) {
                                emptyList()
                            } else {
                                field.suggestions
                                    .filter {
                                        val lower = it.lowercase()
                                        lower.contains(tail) && lower != tail
                                    }
                                    .take(4)
                            }
                        }
                    }

                    Column(
                        modifier = Modifier.fillMaxWidth(),
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Text(
                            text = field.label,
                            fontFamily = SuperappColors.Mono,
                            fontSize = 10.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = if (focused) SuperappColors.Ink else SuperappColors.InkMuted,
                        )
                        val shape = RoundedCornerShape(7.dp)
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = 38.dp)
                                .clip(shape)
                                .background(SuperappColors.Surface)
                                .border(
                                    1.dp,
                                    if (focused) SuperappColors.BorderFocused else SuperappColors.Border,
                                    shape,
                                )
                                .padding(horizontal = 10.dp, vertical = 8.dp),
                            contentAlignment = Alignment.CenterStart,
                        ) {
                            if (interactive && !field.readOnly) {
                                BasicTextField(
                                    value = fieldValue,
                                    onValueChange = { next ->
                                        val textChanged = next.text != fieldValue.text
                                        fieldValue = next
                                        if (!field.secret) {
                                            scrollStore.updateTextFieldValue(panelId, fieldKey, next)
                                        }
                                        if (textChanged) {
                                            store.setFormField(panelId, field.id, next.text)
                                        }
                                    },
                                    singleLine = true,
                                    keyboardOptions = if (field.secret) {
                                        KeyboardOptions(
                                            keyboardType = KeyboardType.Password,
                                            autoCorrectEnabled = false,
                                        )
                                    } else {
                                        KeyboardOptions.Default
                                    },
                                    visualTransformation = if (field.secret) {
                                        PasswordVisualTransformation()
                                    } else {
                                        VisualTransformation.None
                                    },
                                    textStyle = TextStyle(
                                        color = SuperappColors.Ink,
                                        fontSize = 13.5.sp,
                                        fontFamily = SuperappColors.Sans,
                                    ),
                                    cursorBrush = SolidColor(SuperappColors.Ink),
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .focusRequester(focusRequester)
                                        .onFocusChanged { st ->
                                            val prev = focused
                                            focused = st.isFocused
                                            if (st.isFocused) {
                                                scrollStore.setInputFocused(panelId, fieldKey)
                                            } else if (
                                                prev &&
                                                !scrollStore.isPanelRemounting(
                                                    store.snapshot.value,
                                                    panelId,
                                                    inSidebar,
                                                    isFullscreen,
                                                )
                                            ) {
                                                scrollStore.clearInputFocusIfMatches(panelId, fieldKey)
                                            }
                                        },
                                    decorationBox = { inner ->
                                        if (fieldValue.text.isEmpty()) {
                                            Text(
                                                text = field.placeholder,
                                                fontSize = 13.5.sp,
                                                color = SuperappColors.InkMuted,
                                            )
                                        }
                                        inner()
                                    },
                                )
                            } else {
                                val shown = when {
                                    field.value.isEmpty() -> field.placeholder
                                    field.secret -> "•".repeat(field.value.length)
                                    else -> field.value
                                }
                                Text(
                                    text = shown,
                                    fontSize = 13.5.sp,
                                    color = if (field.value.isEmpty()) {
                                        SuperappColors.InkMuted
                                    } else {
                                        SuperappColors.InkSecondary
                                    },
                                )
                            }
                        }

                        if (matchingSuggestions.isNotEmpty()) {
                            FlowRow(
                                horizontalArrangement = Arrangement.spacedBy(5.dp),
                                verticalArrangement = Arrangement.spacedBy(5.dp),
                            ) {
                                for (sug in matchingSuggestions) {
                                    val chipShape = RoundedCornerShape(6.dp)
                                    Box(
                                        modifier = Modifier
                                            .clip(chipShape)
                                            .background(SuperappColors.Surface)
                                            .border(1.dp, SuperappColors.Border, chipShape)
                                            .clickable {
                                                val isCsvField = field.id == "to" ||
                                                    field.id == "cc" ||
                                                    field.id == "guests" ||
                                                    field.id == "reminders"
                                                val updated = if (!isCsvField) {
                                                    sug
                                                } else {
                                                    val rawTail = fieldValue.text.substringAfterLast(',').trimStart()
                                                    val optPrefix = if (field.id == "guests" && rawTail.startsWith('?')) "?" else ""
                                                    val head = if (fieldValue.text.contains(',')) {
                                                        fieldValue.text.substringBeforeLast(',').trimEnd() + ", "
                                                    } else {
                                                        ""
                                                    }
                                                    "$head$optPrefix$sug, "
                                                }
                                                val nextVal = TextFieldValue(updated, TextRange(updated.length))
                                                fieldValue = nextVal
                                                scrollStore.updateTextFieldValue(panelId, fieldKey, nextVal)
                                                store.setFormField(panelId, field.id, updated)
                                            }
                                            .padding(horizontal = 8.dp, vertical = 4.dp),
                                    ) {
                                        Text(
                                            text = sug,
                                            fontSize = 11.5.sp,
                                            color = SuperappColors.InkSecondary,
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
                is FormFieldDto.Toggle -> {
                    val enabled = field.checked
                    val detailText = field.detail?.takeIf { it.isNotEmpty() }
                        ?: if (enabled) "On" else "Off"
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(7.dp))
                            .then(
                                if (interactive && !field.readOnly) {
                                    Modifier.clickable { store.toggleFormField(panelId, field.id) }
                                } else {
                                    Modifier
                                },
                            )
                            .padding(vertical = 4.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Text(
                                text = field.label,
                                fontFamily = SuperappColors.Mono,
                                fontSize = 10.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = SuperappColors.InkMuted,
                            )
                            Text(
                                text = detailText,
                                fontSize = 12.5.sp,
                                color = if (field.readOnly) SuperappColors.InkMuted else SuperappColors.Ink,
                            )
                        }
                        Box(
                            modifier = Modifier
                                .width(38.dp)
                                .height(22.dp)
                                .clip(CircleShape)
                                .background(if (enabled) SuperappColors.Ink else SuperappColors.Surface)
                                .border(
                                    1.dp,
                                    if (enabled) SuperappColors.Ink else SuperappColors.Border,
                                    CircleShape,
                                )
                                .padding(3.dp),
                            contentAlignment = if (enabled) Alignment.CenterEnd else Alignment.CenterStart,
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(14.dp)
                                    .clip(CircleShape)
                                    .background(if (enabled) SuperappColors.InkInverse else SuperappColors.InkMuted),
                            )
                        }
                    }
                }
                is FormFieldDto.AttachmentList -> {
                    Column(
                        modifier = Modifier.fillMaxWidth(),
                        verticalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        Text(
                            text = field.label,
                            fontFamily = SuperappColors.Mono,
                            fontSize = 10.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = SuperappColors.InkMuted,
                        )
                        FlowRow(
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            for (att in field.items) {
                                val shape = RoundedCornerShape(7.dp)
                                Row(
                                    modifier = Modifier
                                        .clip(shape)
                                        .background(SuperappColors.Surface)
                                        .border(1.dp, SuperappColors.Border, shape)
                                        .padding(horizontal = 9.dp, vertical = 6.dp),
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Text(
                                        text = "${att.filename} · ${formatByteSize(att.sizeBytes)}",
                                        fontSize = 11.5.sp,
                                        color = SuperappColors.Ink,
                                    )
                                    if (interactive && att.removable) {
                                        Text(
                                            text = "×",
                                            fontSize = 13.sp,
                                            fontWeight = FontWeight.Medium,
                                            color = SuperappColors.InkMuted,
                                            modifier = Modifier.clickable {
                                                store.removeDraftAttachment(panelId, att.id)
                                            },
                                        )
                                    }
                                }
                            }
                            if (interactive && field.canAdd) {
                                val shape = RoundedCornerShape(7.dp)
                                Box(
                                    modifier = Modifier
                                        .clip(shape)
                                        .background(SuperappColors.Surface)
                                        .border(1.dp, SuperappColors.BorderPreview, shape)
                                        .clickable {
                                            store.runPanelAction(panelId, "draft.attach")
                                        }
                                        .padding(horizontal = 10.dp, vertical = 6.dp),
                                ) {
                                    Text(
                                        text = "+ Attach",
                                        fontSize = 12.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = SuperappColors.Ink,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
