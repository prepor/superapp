/**
 * Native Jetpack Compose renderer for Tier-2 curated monochrome custom panel primitives
 * (`BrickDto.Custom(CustomUiNodeDto)`).
 *
 * Strictly adheres to Superapp v2 monochrome tokens (`SuperappColors`), zero Material3,
 * zero WebView, >= 44dp Galaxy Fold 8 touch targets, selectable prose (`SelectionContainer`),
 * and depth-bounded lightweight miniatures during 120Hz Overview zoom (`interactive = false`).
 */
package dev.superapp.v2

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

private const val MAX_INTERACTIVE_DEPTH = 32
private const val MAX_OVERVIEW_DEPTH = 12

private enum class ParentLayout {
    Column,
    Row,
    Wrap,
}

private fun isBlockFlexInRow(kind: CustomNodeKindDto): Boolean = when (kind) {
    is CustomNodeKindDto.Card,
    is CustomNodeKindDto.Metric,
    is CustomNodeKindDto.Column,
    is CustomNodeKindDto.Scroll,
    is CustomNodeKindDto.Progress,
    is CustomNodeKindDto.BarChart,
    is CustomNodeKindDto.Sparkline,
    is CustomNodeKindDto.Input,
    -> true
    else -> false
}

private fun isShortRowTrailingNode(node: CustomUiNodeDto): Boolean {
    if (node.style.flexWeight != null || node.style.fillWidth) return false
    return when (val k = node.kind) {
        is CustomNodeKindDto.Badge, is CustomNodeKindDto.Button -> true
        is CustomNodeKindDto.Text -> k.text.length <= 24
        else -> false
    }
}

@Composable
fun CustomPanelBrick(
    panelId: Long,
    generation: Long,
    node: CustomUiNodeDto,
    interactive: Boolean,
    store: CoreStore,
    modifier: Modifier = Modifier,
) {
    CustomNodeView(
        panelId = panelId,
        generation = generation,
        node = node,
        depth = 0,
        parentLayout = ParentLayout.Column,
        insideClickable = false,
        interactive = interactive,
        store = store,
        modifier = modifier,
    )
}

private fun mapFontSize(size: String): TextUnit = when (size) {
    "xs" -> 11.sp
    "sm" -> 12.sp
    "md" -> 14.sp
    "lg" -> 18.sp
    "xl" -> 22.sp
    "display" -> 28.sp
    else -> 14.sp
}

private fun mapFontWeight(weight: String): FontWeight = when (weight) {
    "light" -> FontWeight.Light
    "medium" -> FontWeight.Medium
    "semibold" -> FontWeight.SemiBold
    else -> FontWeight.Normal
}

private fun resolveSurface(surface: String): Color = when (surface) {
    "surface" -> SuperappColors.Surface
    "inset" -> SuperappColors.InsetBg
    "cursor" -> SuperappColors.CursorBg
    else -> Color.Transparent
}

private fun resolveInk(style: CustomStyleDto): Color {
    when (style.tone) {
        "alert" -> return SuperappColors.Alert
        "signal" -> return SuperappColors.Signal
        "strong" -> return SuperappColors.Ink
    }
    return when (style.ink) {
        "secondary" -> SuperappColors.InkSecondary
        "muted" -> SuperappColors.InkMuted
        "inverse" -> SuperappColors.InkInverse
        else -> SuperappColors.Ink
    }
}

private fun applyStyleModifier(base: Modifier, style: CustomStyleDto): Modifier {
    var m = base
    if (style.fillWidth) {
        m = m.fillMaxWidth()
    }
    val shape = RoundedCornerShape(style.radiusPx.dp)
    val bg = resolveSurface(style.surface)
    if (style.radiusPx > 0) {
        m = m.clip(shape)
    }
    if (bg != Color.Transparent) {
        m = m.background(bg, shape)
    }
    if (style.border) {
        val borderColor = if (style.tone == "alert") SuperappColors.Alert else SuperappColors.Border
        m = m.border(1.dp, borderColor, shape)
    }
    if (style.padXPx > 0 || style.padYPx > 0) {
        m = m.padding(horizontal = style.padXPx.dp, vertical = style.padYPx.dp)
    }
    return m
}

private fun jsonEscapedString(value: String): String {
    val sb = StringBuilder(value.length + 2)
    sb.append('"')
    for (ch in value) {
        when (ch) {
            '"' -> sb.append("\\\"")
            '\\' -> sb.append("\\\\")
            '\n' -> sb.append("\\n")
            '\r' -> sb.append("\\r")
            '\t' -> sb.append("\\t")
            else -> if (ch.code < 0x20) {
                sb.append("\\u%04x".format(ch.code))
            } else {
                sb.append(ch)
            }
        }
    }
    sb.append('"')
    return sb.toString()
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun CustomNodeView(
    panelId: Long,
    generation: Long,
    node: CustomUiNodeDto,
    depth: Int,
    parentLayout: ParentLayout,
    insideClickable: Boolean,
    interactive: Boolean,
    store: CoreStore,
    modifier: Modifier = Modifier,
) {
    val maxDepth = if (interactive) MAX_INTERACTIVE_DEPTH else MAX_OVERVIEW_DEPTH
    if (depth >= maxDepth) return

    val style = node.style
    val fillInCol = if (parentLayout == ParentLayout.Column) Modifier.fillMaxWidth() else Modifier

    when (val kind = node.kind) {
        is CustomNodeKindDto.Column -> {
            val hAlign = when (style.align) {
                "center" -> Alignment.CenterHorizontally
                "end" -> Alignment.End
                else -> Alignment.Start
            }
            val vArr = when (style.justify) {
                "center" -> Arrangement.Center
                "end" -> Arrangement.Bottom
                "spaceBetween" -> Arrangement.SpaceBetween
                else -> if (style.gapPx > 0) Arrangement.spacedBy(style.gapPx.dp) else Arrangement.Top
            }
            Column(
                modifier = applyStyleModifier(modifier.then(fillInCol), style),
                verticalArrangement = vArr,
                horizontalAlignment = hAlign,
            ) {
                for (child in node.children) {
                    CustomNodeView(
                        panelId = panelId,
                        generation = generation,
                        node = child,
                        depth = depth + 1,
                        parentLayout = ParentLayout.Column,
                        insideClickable = insideClickable,
                        interactive = interactive,
                        store = store,
                    )
                }
            }
        }

        is CustomNodeKindDto.Row -> {
            val vAlign = when (style.align) {
                "center" -> Alignment.CenterVertically
                "end" -> Alignment.Bottom
                else -> Alignment.Top
            }
            val hArr = when (style.justify) {
                "center" -> Arrangement.Center
                "end" -> Arrangement.End
                "spaceBetween" -> Arrangement.SpaceBetween
                else -> if (style.gapPx > 0) Arrangement.spacedBy(style.gapPx.dp) else Arrangement.Start
            }
            val absorbLeadingText = style.justify == "spaceBetween" &&
                node.children.size == 2 &&
                node.children[0].kind is CustomNodeKindDto.Text &&
                node.children[0].style.flexWeight == null &&
                isShortRowTrailingNode(node.children[1])
            Row(
                modifier = applyStyleModifier(modifier.then(fillInCol), style),
                horizontalArrangement = hArr,
                verticalAlignment = vAlign,
            ) {
                node.children.forEachIndexed { idx, child ->
                    val weight = child.style.flexWeight
                    val childMod = when {
                        weight != null && weight > 0 -> Modifier.weight(weight.toFloat())
                        absorbLeadingText && idx == 0 -> Modifier.weight(1f)
                        isBlockFlexInRow(child.kind) -> Modifier.weight(1f)
                        else -> Modifier
                    }
                    CustomNodeView(
                        panelId = panelId,
                        generation = generation,
                        node = child,
                        depth = depth + 1,
                        parentLayout = ParentLayout.Row,
                        insideClickable = insideClickable,
                        interactive = interactive,
                        store = store,
                        modifier = childMod,
                    )
                }
            }
        }

        is CustomNodeKindDto.Wrap -> {
            val gap = style.gapPx.coerceAtLeast(4).dp
            FlowRow(
                modifier = applyStyleModifier(modifier.then(fillInCol), style),
                horizontalArrangement = Arrangement.spacedBy(gap),
                verticalArrangement = Arrangement.spacedBy(gap),
            ) {
                for (child in node.children) {
                    CustomNodeView(
                        panelId = panelId,
                        generation = generation,
                        node = child,
                        depth = depth + 1,
                        parentLayout = ParentLayout.Wrap,
                        insideClickable = insideClickable,
                        interactive = interactive,
                        store = store,
                    )
                }
            }
        }

        is CustomNodeKindDto.Card -> {
            val radius = (if (style.radiusPx > 0) style.radiusPx else 8).dp
            val shape = RoundedCornerShape(radius)
            val bg = if (style.surface == "transparent") SuperappColors.InsetBg else resolveSurface(style.surface)
            val borderColor = when {
                style.tone == "alert" -> SuperappColors.Alert
                style.surface == "cursor" -> SuperappColors.BorderFocused
                else -> SuperappColors.BorderSubtle
            }
            val padX = (if (style.padXPx > 0) style.padXPx else 12).dp
            val padY = (if (style.padYPx > 0) style.padYPx else 10).dp
            val gap = (if (style.gapPx > 0) style.gapPx else 6).dp
            val hAlign = when (style.align) {
                "center" -> Alignment.CenterHorizontally
                "end" -> Alignment.End
                else -> Alignment.Start
            }
            val clickCb = kind.onClick
            val isClickable = interactive && clickCb != null
            val cardMod = modifier
                .then(fillInCol)
                .clip(shape)
                .background(bg, shape)
                .border(1.dp, borderColor, shape)
                .then(
                    if (interactive && clickCb != null) {
                        Modifier.clickable {
                            store.customPanelEvent(panelId, generation, clickCb, "{}")
                        }
                    } else {
                        Modifier
                    },
                )
                .padding(horizontal = padX, vertical = padY)
            Column(
                modifier = cardMod,
                verticalArrangement = Arrangement.spacedBy(gap),
                horizontalAlignment = hAlign,
            ) {
                for (child in node.children) {
                    CustomNodeView(
                        panelId = panelId,
                        generation = generation,
                        node = child,
                        depth = depth + 1,
                        parentLayout = ParentLayout.Column,
                        insideClickable = insideClickable || isClickable,
                        interactive = interactive,
                        store = store,
                    )
                }
            }
        }

        is CustomNodeKindDto.Scroll -> {
            val maxH = kind.maxHeightPx
            val scrollMod = if (interactive && maxH != null) {
                modifier
                    .then(fillInCol)
                    .heightIn(max = maxH.dp)
                    .verticalScroll(rememberScrollState())
            } else if (maxH != null) {
                modifier.then(fillInCol).heightIn(max = maxH.dp)
            } else {
                modifier.then(fillInCol)
            }
            Column(
                modifier = applyStyleModifier(scrollMod, style),
                verticalArrangement = Arrangement.spacedBy(style.gapPx.dp),
            ) {
                for (child in node.children) {
                    CustomNodeView(
                        panelId = panelId,
                        generation = generation,
                        node = child,
                        depth = depth + 1,
                        parentLayout = ParentLayout.Column,
                        insideClickable = insideClickable,
                        interactive = interactive,
                        store = store,
                    )
                }
            }
        }

        is CustomNodeKindDto.Divider -> {
            Box(
                modifier = modifier
                    .fillMaxWidth()
                    .padding(vertical = 4.dp)
                    .height(1.dp)
                    .background(SuperappColors.BorderSubtle),
            )
        }

        is CustomNodeKindDto.Spacer -> {
            Spacer(modifier = modifier.size(kind.sizePx.dp))
        }

        is CustomNodeKindDto.Text -> {
            val fontSize = mapFontSize(style.fontSize)
            val fontWeight = mapFontWeight(style.fontWeight)
            val fontFamily = if (style.mono) SuperappColors.Mono else SuperappColors.Sans
            val ink = resolveInk(style)
            val textMod = applyStyleModifier(modifier, style)
            val content: @Composable () -> Unit = {
                Text(
                    text = kind.text,
                    modifier = textMod,
                    color = ink,
                    fontSize = fontSize,
                    fontWeight = fontWeight,
                    fontFamily = fontFamily,
                    lineHeight = (fontSize.value * 1.45f).sp,
                    overflow = if (style.truncate) TextOverflow.Ellipsis else TextOverflow.Clip,
                    maxLines = if (style.truncate) 1 else Int.MAX_VALUE,
                )
            }
            if (interactive && kind.selectable && !insideClickable && !style.truncate) {
                SelectionContainer { content() }
            } else {
                content()
            }
        }

        is CustomNodeKindDto.Metric -> {
            val shape = RoundedCornerShape(8.dp)
            val bg = if (style.surface == "transparent") SuperappColors.InsetBg else resolveSurface(style.surface)
            val valColor = if (kind.tone == "alert") SuperappColors.Alert else SuperappColors.Ink
            Column(
                modifier = modifier
                    .then(fillInCol)
                    .clip(shape)
                    .background(bg, shape)
                    .border(1.dp, SuperappColors.BorderSubtle, shape)
                    .padding(horizontal = 12.dp, vertical = 9.dp),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    if (kind.tone == "signal" || kind.tone == "alert") {
                        Box(
                            modifier = Modifier
                                .size(6.dp)
                                .clip(CircleShape)
                                .background(
                                    if (kind.tone == "alert") SuperappColors.Alert else SuperappColors.Signal,
                                ),
                        )
                    }
                    Text(
                        text = kind.label,
                        modifier = Modifier.weight(1f, fill = false),
                        color = SuperappColors.InkMuted,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Text(
                    text = kind.value,
                    color = valColor,
                    fontSize = 22.sp,
                    fontWeight = FontWeight.Light,
                    lineHeight = 26.sp,
                )
                if (!kind.detail.isNullOrBlank()) {
                    Text(
                        text = kind.detail,
                        color = SuperappColors.InkSecondary,
                        fontSize = 11.5.sp,
                    )
                }
            }
        }

        is CustomNodeKindDto.Badge -> {
            val (bg, fg, borderC) = when (kind.tone) {
                "alert" -> Triple(SuperappColors.AlertSoft, SuperappColors.Alert, SuperappColors.AlertSoft)
                "strong" -> Triple(SuperappColors.Ink, SuperappColors.InkInverse, SuperappColors.Ink)
                "signal" -> Triple(SuperappColors.InsetBg, SuperappColors.Ink, SuperappColors.BorderSubtle)
                else -> Triple(SuperappColors.InsetBg, SuperappColors.InkSecondary, SuperappColors.BorderSubtle)
            }
            val dotColor = when (kind.tone) {
                "alert" -> SuperappColors.Alert
                "signal" -> SuperappColors.Signal
                else -> null
            }
            val shape = CircleShape
            Row(
                modifier = modifier
                    .clip(shape)
                    .background(bg, shape)
                    .border(1.dp, borderC, shape)
                    .padding(horizontal = 8.dp, vertical = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                if (dotColor != null) {
                    Box(
                        modifier = Modifier
                            .size(5.dp)
                            .clip(CircleShape)
                            .background(dotColor),
                    )
                }
                Text(
                    text = kind.label,
                    color = fg,
                    fontSize = 10.5.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }

        is CustomNodeKindDto.Progress -> {
            val frac = (kind.valuePermille.coerceIn(0, 1000)) / 1000f
            val fillColor = when (kind.tone) {
                "alert" -> SuperappColors.Alert
                "signal" -> SuperappColors.Signal
                else -> SuperappColors.Ink
            }
            Column(
                modifier = applyStyleModifier(modifier.fillMaxWidth(), style),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                if (!kind.label.isNullOrBlank()) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = kind.label,
                            modifier = Modifier.weight(1f),
                            color = SuperappColors.InkSecondary,
                            fontSize = 12.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = "${(frac * 100f).toInt()}%",
                            color = SuperappColors.InkMuted,
                            fontSize = 11.5.sp,
                            fontFamily = SuperappColors.Mono,
                        )
                    }
                }
                Canvas(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(6.dp),
                ) {
                    val r = CornerRadius(3.dp.toPx(), 3.dp.toPx())
                    drawRoundRect(color = SuperappColors.BorderSubtle, cornerRadius = r)
                    if (frac > 0f) {
                        drawRoundRect(
                            color = fillColor,
                            size = Size(size.width * frac, size.height),
                            cornerRadius = r,
                        )
                    }
                }
            }
        }

        is CustomNodeKindDto.BarChart -> {
            val maxV = (kind.maxValue?.takeIf { it > 0L }
                ?: kind.items.maxOfOrNull { it.value.coerceAtLeast(0L) }?.coerceAtLeast(1L)
                ?: 1L).toFloat()
            Column(
                modifier = applyStyleModifier(modifier.fillMaxWidth(), style),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                for (item in kind.items) {
                    val frac = (item.value.coerceAtLeast(0L).toFloat() / maxV).coerceIn(0f, 1f)
                    val barColor = when (item.tone) {
                        "alert" -> SuperappColors.Alert
                        "signal" -> SuperappColors.Signal
                        "strong" -> SuperappColors.Ink
                        else -> SuperappColors.InkSecondary
                    }
                    Column(
                        modifier = Modifier.fillMaxWidth(),
                        verticalArrangement = Arrangement.spacedBy(3.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = item.label,
                                modifier = Modifier.weight(1f),
                                color = SuperappColors.Ink,
                                fontSize = 12.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Spacer(modifier = Modifier.width(8.dp))
                            Text(
                                text = item.detail ?: item.value.toString(),
                                color = SuperappColors.InkMuted,
                                fontSize = 11.5.sp,
                                fontFamily = SuperappColors.Mono,
                            )
                        }
                        Canvas(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(6.dp),
                        ) {
                            val r = CornerRadius(2.dp.toPx(), 2.dp.toPx())
                            drawRoundRect(color = SuperappColors.InsetBg, cornerRadius = r)
                            if (frac > 0f) {
                                drawRoundRect(
                                    color = barColor,
                                    size = Size(size.width * frac, size.height),
                                    cornerRadius = r,
                                )
                            }
                        }
                    }
                }
            }
        }

        is CustomNodeKindDto.Sparkline -> {
            val barColor = when (kind.tone) {
                "alert" -> SuperappColors.Alert
                "signal" -> SuperappColors.Signal
                else -> SuperappColors.Ink
            }
            Column(
                modifier = applyStyleModifier(modifier.fillMaxWidth(), style),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                if (!kind.label.isNullOrBlank()) {
                    Text(
                        text = kind.label,
                        color = SuperappColors.InkMuted,
                        fontSize = 11.5.sp,
                    )
                }
                if (kind.values.isNotEmpty()) {
                    val minV = kind.values.min().toDouble()
                    val maxV = kind.values.max().toDouble()
                    val span = (maxV - minV).coerceAtLeast(1.0)
                    Canvas(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(30.dp),
                    ) {
                        val count = kind.values.size
                        val gapPx = 2.dp.toPx()
                        val barW = ((size.width - gapPx * (count - 1)) / count).coerceAtLeast(1f)
                        kind.values.forEachIndexed { idx, v ->
                            val frac = ((v.toDouble() - minV) / span).coerceIn(0.08, 1.0).toFloat()
                            val h = (size.height * frac).coerceAtLeast(2.dp.toPx())
                            val x = idx * (barW + gapPx)
                            drawRoundRect(
                                color = barColor,
                                topLeft = Offset(x, size.height - h),
                                size = Size(barW, h),
                                cornerRadius = CornerRadius(1.dp.toPx(), 1.dp.toPx()),
                            )
                        }
                    }
                }
            }
        }

        is CustomNodeKindDto.Spinner -> {
            Row(
                modifier = modifier.padding(vertical = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(7.dp),
            ) {
                Box(
                    modifier = Modifier
                        .size(6.dp)
                        .clip(CircleShape)
                        .background(SuperappColors.InkMuted),
                )
                Text(
                    text = kind.label ?: "Loading…",
                    color = SuperappColors.InkSecondary,
                    fontSize = 12.5.sp,
                )
            }
        }

        is CustomNodeKindDto.Button -> {
            val (bg, fg, borderC) = if (kind.disabled) {
                Triple(SuperappColors.InsetBg, SuperappColors.InkMuted, SuperappColors.BorderSubtle)
            } else {
                when (kind.tone) {
                    "strong" -> Triple(SuperappColors.Ink, SuperappColors.InkInverse, SuperappColors.Ink)
                    "alert" -> Triple(SuperappColors.AlertSoft, SuperappColors.Alert, SuperappColors.Alert)
                    else -> Triple(SuperappColors.Surface, SuperappColors.Ink, SuperappColors.Border)
                }
            }
            val shape = RoundedCornerShape(SuperappDimens.PillCorner)
            Box(
                modifier = modifier
                    .defaultMinSize(minHeight = SuperappDimens.TouchMin)
                    .clip(shape)
                    .background(bg, shape)
                    .border(1.dp, borderC, shape)
                    .then(
                        if (interactive && !kind.disabled) {
                            Modifier.clickable {
                                store.customPanelEvent(panelId, generation, kind.onClick, "{}")
                            }
                        } else {
                            Modifier
                        },
                    )
                    .padding(horizontal = 14.dp, vertical = 10.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = kind.label,
                    color = fg,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }

        is CustomNodeKindDto.Toggle -> {
            Row(
                modifier = modifier
                    .defaultMinSize(minHeight = SuperappDimens.TouchMin)
                    .then(
                        if (interactive && !kind.disabled) {
                            Modifier.clickable {
                                val next = !kind.checked
                                store.customPanelEvent(panelId, generation, kind.onChange, """{"checked":$next}""")
                            }
                        } else {
                            Modifier
                        },
                    )
                    .padding(vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                val trackColor = if (kind.checked) SuperappColors.Ink else SuperappColors.Border
                Box(
                    modifier = Modifier
                        .size(width = 36.dp, height = 22.dp)
                        .clip(RoundedCornerShape(11.dp))
                        .background(trackColor)
                        .padding(2.dp),
                    contentAlignment = if (kind.checked) Alignment.CenterEnd else Alignment.CenterStart,
                ) {
                    Box(
                        modifier = Modifier
                            .size(18.dp)
                            .clip(CircleShape)
                            .background(SuperappColors.Surface),
                    )
                }
                Text(
                    text = kind.label,
                    color = if (kind.disabled) SuperappColors.InkMuted else SuperappColors.Ink,
                    fontSize = 13.5.sp,
                )
            }
        }

        is CustomNodeKindDto.Tabs -> {
            FlowRow(
                modifier = modifier
                    .fillMaxWidth()
                    .padding(bottom = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                for (item in kind.items) {
                    val active = item.id == kind.activeId
                    val shape = RoundedCornerShape(SuperappDimens.PillCorner)
                    Box(
                        modifier = Modifier
                            .defaultMinSize(minHeight = 36.dp)
                            .clip(shape)
                            .background(if (active) SuperappColors.CursorBg else Color.Transparent, shape)
                            .then(
                                if (interactive) {
                                    Modifier.clickable {
                                        val payload = """{"id":${jsonEscapedString(item.id)}}"""
                                        store.customPanelEvent(panelId, generation, kind.onSelect, payload)
                                    }
                                } else {
                                    Modifier
                                },
                            )
                            .padding(horizontal = 12.dp, vertical = 8.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = item.label,
                            color = if (active) SuperappColors.Ink else SuperappColors.InkSecondary,
                            fontSize = 12.5.sp,
                            fontWeight = if (active) FontWeight.Medium else FontWeight.Normal,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }

        is CustomNodeKindDto.Input -> {
            val shape = RoundedCornerShape(SuperappDimens.PillCorner)
            val boxMod = modifier
                .fillMaxWidth()
                .defaultMinSize(minHeight = if (kind.multiline) 80.dp else SuperappDimens.TouchMin)
                .clip(shape)
                .background(SuperappColors.Surface, shape)
                .border(1.dp, SuperappColors.Border, shape)
                .padding(horizontal = 12.dp, vertical = 10.dp)
            if (interactive) {
                Box(modifier = boxMod, contentAlignment = Alignment.TopStart) {
                    BasicTextField(
                        value = kind.value,
                        onValueChange = { next ->
                            store.setCustomPanelInput(panelId, generation, kind.inputId, next, kind.onChange)
                        },
                        singleLine = !kind.multiline,
                        textStyle = TextStyle(
                            color = SuperappColors.Ink,
                            fontSize = 14.sp,
                            fontFamily = SuperappColors.Sans,
                            lineHeight = 20.sp,
                        ),
                        cursorBrush = SolidColor(SuperappColors.Ink),
                        keyboardOptions = KeyboardOptions(
                            imeAction = if (kind.multiline) ImeAction.Default else ImeAction.Done,
                        ),
                        keyboardActions = KeyboardActions(
                            onDone = {
                                if (kind.onSubmit != null) {
                                    store.submitCustomPanelInput(panelId, generation, kind.inputId)
                                }
                            },
                        ),
                        modifier = Modifier.fillMaxWidth(),
                        decorationBox = { inner ->
                            if (kind.value.isEmpty() && kind.placeholder.isNotEmpty()) {
                                Text(
                                    text = kind.placeholder,
                                    color = SuperappColors.InkMuted,
                                    fontSize = 14.sp,
                                )
                            }
                            inner()
                        },
                    )
                }
            } else {
                Box(modifier = boxMod, contentAlignment = Alignment.CenterStart) {
                    Text(
                        text = kind.value.ifEmpty { kind.placeholder },
                        color = if (kind.value.isEmpty()) SuperappColors.InkMuted else SuperappColors.Ink,
                        fontSize = 13.5.sp,
                        maxLines = if (kind.multiline) 3 else 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}
