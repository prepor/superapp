/**
 * Native Jetpack Compose GPU renderer for `BrickDto.RichDocument` (Omamail-based
 * Reader & Original View, zero WebView, 120 FPS Overview-safe) and received email
 * `AttachmentsStrip`.
 */
package dev.superapp.v2

import android.graphics.BitmapFactory
import android.util.LruCache
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.InlineTextContent
import androidx.compose.foundation.text.appendInlineContent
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
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.Placeholder
import androidx.compose.ui.text.PlaceholderVerticalAlign
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.File

private object LocalBitmapCache {
    // Byte-bounded 8 MiB decoded image cache (prevents OOM across rich newsletters).
    private val cache = object : LruCache<String, ImageBitmap>(8 * 1024 * 1024) {
        override fun sizeOf(key: String, value: ImageBitmap): Int =
            (value.width * value.height * 4).coerceAtLeast(1)
    }

    fun get(path: String): ImageBitmap? = cache.get(path)

    fun put(path: String, bmp: ImageBitmap) {
        cache.put(path, bmp)
    }
}

private fun decodeSampledBitmap(path: String, maxDimPx: Int = 1200): ImageBitmap? {
    val f = File(path)
    if (!f.exists()) return null
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeFile(path, bounds)
    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
    var sample = 1
    val longest = maxOf(bounds.outWidth, bounds.outHeight)
    while (longest / sample > maxDimPx) {
        sample *= 2
    }
    val opts = BitmapFactory.Options().apply { inSampleSize = sample }
    return BitmapFactory.decodeFile(path, opts)?.asImageBitmap()
}

@Composable
private fun rememberLocalImage(path: String?): ImageBitmap? {
    var bmp by remember(path) { mutableStateOf(path?.let { LocalBitmapCache.get(it) }) }
    LaunchedEffect(path) {
        if (path == null || bmp != null) return@LaunchedEffect
        val decoded = withContext(Dispatchers.IO) {
            decodeSampledBitmap(path)
        }
        if (decoded != null) {
            LocalBitmapCache.put(path, decoded)
            bmp = decoded
        }
    }
    return bmp
}

internal data class ImageDisplayDp(val widthDp: Float, val heightDp: Float)

/**
 * Pure aspect-preserving display sizing for mail images: never upscales small logos/icons
 * to full width, and scales oversized banners/photos smoothly within [maxWidthDp] × [maxHeightDp].
 */
internal fun computeImageDisplaySize(
    intrinsicWidthPx: Int,
    intrinsicHeightPx: Int,
    attrWidth: Int?,
    attrHeight: Int?,
    maxWidthDp: Float,
    maxHeightDp: Float = 320f,
    density: Float = 1f,
): ImageDisplayDp {
    val safeMaxW = maxWidthDp.coerceAtLeast(32f)
    val safeMaxH = maxHeightDp.coerceAtLeast(32f)
    val safeDensity = density.coerceAtLeast(0.5f)
    val aw = attrWidth?.takeIf { it > 0 }
    val ah = attrHeight?.takeIf { it > 0 }
    val hasIntrinsic = intrinsicWidthPx > 0 && intrinsicHeightPx > 0
    val naturalW: Float
    val naturalH: Float
    when {
        aw != null && ah != null -> {
            naturalW = aw.toFloat()
            naturalH = ah.toFloat()
        }
        aw != null && hasIntrinsic -> {
            naturalW = aw.toFloat()
            naturalH = naturalW * (intrinsicHeightPx.toFloat() / intrinsicWidthPx.toFloat())
        }
        ah != null && hasIntrinsic -> {
            naturalH = ah.toFloat()
            naturalW = naturalH * (intrinsicWidthPx.toFloat() / intrinsicHeightPx.toFloat())
        }
        hasIntrinsic -> {
            naturalW = intrinsicWidthPx.toFloat() / safeDensity
            naturalH = intrinsicHeightPx.toFloat() / safeDensity
        }
        else -> {
            naturalW = aw?.toFloat() ?: safeMaxW
            naturalH = ah?.toFloat() ?: 180f.coerceAtMost(safeMaxH)
        }
    }
    val scale = minOf(safeMaxW / naturalW, safeMaxH / naturalH, 1f)
    return ImageDisplayDp(
        widthDp = (naturalW * scale).coerceAtLeast(16f),
        heightDp = (naturalH * scale).coerceAtLeast(16f),
    )
}

internal fun formatByteSize(bytes: Long): String = when {
    bytes < 1024L -> "$bytes B"
    bytes < 1024L * 1024L -> "${bytes / 1024L} KB"
    else -> String.format(java.util.Locale.US, "%.1f MB", bytes.toDouble() / (1024.0 * 1024.0))
}

private fun rgbColor(hex: Long?): Color? =
    hex?.let { Color(0xFF000000L or (it and 0xFFFFFFL)) }

private fun textAlignFor(align: String): TextAlign = when (align) {
    "center" -> TextAlign.Center
    "right" -> TextAlign.End
    else -> TextAlign.Start
}

private fun horizontalAlignFor(align: String): Alignment.Horizontal = when (align) {
    "center" -> Alignment.CenterHorizontally
    "right" -> Alignment.End
    else -> Alignment.Start
}

@Composable
internal fun RichDocumentBrick(
    panelId: Long,
    doc: RichDocDto,
    isCompactWidth: Boolean,
    interactive: Boolean,
    store: CoreStore,
) {
    val content: @Composable () -> Unit = {
        Column(
            modifier = Modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(9.dp),
        ) {
            if (!doc.fallbackNote.isNullOrBlank()) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(7.dp))
                        .background(SuperappColors.InsetBg)
                        .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(7.dp))
                        .padding(horizontal = 10.dp, vertical = 6.dp),
                ) {
                    Text(
                        text = doc.fallbackNote,
                        fontSize = 11.5.sp,
                        color = SuperappColors.InkMuted,
                    )
                }
            }
            for (block in doc.blocks) {
                RenderDocBlock(
                    panelId = panelId,
                    block = block,
                    mode = doc.mode,
                    inheritedFg = null,
                    isCompactWidth = isCompactWidth,
                    interactive = interactive,
                    store = store,
                )
            }
        }
    }

    if (interactive) {
        SelectionContainer { content() }
    } else {
        content()
    }
}

@Composable
private fun RenderDocBlock(
    panelId: Long,
    block: DocBlockDto,
    mode: String,
    inheritedFg: Color?,
    isCompactWidth: Boolean,
    interactive: Boolean,
    store: CoreStore,
) {
    val defaultInk = inheritedFg ?: SuperappColors.Ink
    when (block) {
        is DocBlockDto.Heading -> {
            val size = when (block.level) {
                1 -> 20.sp
                2 -> 17.sp
                3 -> 15.sp
                else -> 13.5.sp
            }
            RenderInlineSpans(
                panelId = panelId,
                spans = block.spans,
                fontSize = size,
                lineHeight = size * 1.3f,
                baseWeight = FontWeight.SemiBold,
                baseColor = defaultInk,
                align = block.align,
                interactive = interactive,
                store = store,
            )
        }
        is DocBlockDto.Paragraph -> {
            RenderInlineSpans(
                panelId = panelId,
                spans = block.spans,
                fontSize = 14.sp,
                lineHeight = 21.sp,
                baseWeight = FontWeight.Normal,
                baseColor = defaultInk,
                align = block.align,
                interactive = interactive,
                store = store,
            )
        }
        is DocBlockDto.Quote -> {
            val isCollapsible = block.collapsedLabel != null
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (isCollapsible) {
                    val label = if (block.expanded) {
                        "▾ Hide quoted"
                    } else {
                        "⋯ ${block.collapsedLabel.orEmpty().ifBlank { "Show quoted text" }}"
                    }
                    Box(
                        modifier = Modifier
                            .clip(RoundedCornerShape(6.dp))
                            .background(SuperappColors.InsetBg)
                            .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(6.dp))
                            .then(
                                if (interactive) {
                                    Modifier.clickable {
                                        store.toggleRichQuote(panelId, block.toggleId)
                                    }
                                } else {
                                    Modifier
                                }
                            )
                            .padding(horizontal = 10.dp, vertical = 6.dp),
                    ) {
                        Text(
                            text = label,
                            fontSize = 11.5.sp,
                            color = SuperappColors.InkSecondary,
                        )
                    }
                }
                if (block.expanded || !isCollapsible) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .drawBehind {
                                drawRoundRect(
                                    color = SuperappColors.BorderPreview,
                                    topLeft = Offset(0f, 2.dp.toPx()),
                                    size = Size(2.5.dp.toPx(), (size.height - 4.dp.toPx()).coerceAtLeast(0f)),
                                    cornerRadius = CornerRadius(2.dp.toPx(), 2.dp.toPx()),
                                )
                            }
                            .padding(start = 12.dp),
                        verticalArrangement = Arrangement.spacedBy(7.dp),
                    ) {
                        for (inner in block.blocks) {
                            RenderDocBlock(
                                panelId = panelId,
                                block = inner,
                                mode = mode,
                                inheritedFg = SuperappColors.InkSecondary,
                                isCompactWidth = isCompactWidth,
                                interactive = interactive,
                                store = store,
                            )
                        }
                    }
                }
            }
        }
        is DocBlockDto.ListBlock -> {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                block.items.forEachIndexed { idx, itemBlocks ->
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.Top,
                    ) {
                        Text(
                            text = if (block.ordered) "${idx + 1}." else "•",
                            fontSize = 13.5.sp,
                            color = SuperappColors.InkMuted,
                            modifier = Modifier.width(20.dp),
                        )
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(5.dp),
                        ) {
                            for (inner in itemBlocks) {
                                RenderDocBlock(
                                    panelId = panelId,
                                    block = inner,
                                    mode = mode,
                                    inheritedFg = inheritedFg,
                                    isCompactWidth = isCompactWidth,
                                    interactive = interactive,
                                    store = store,
                                )
                            }
                        }
                    }
                }
            }
        }
        is DocBlockDto.CodeBlock -> {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(SuperappColors.InsetBg)
                    .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(8.dp))
                    .padding(11.dp),
            ) {
                Text(
                    text = block.text,
                    fontFamily = SuperappColors.Mono,
                    fontSize = 12.sp,
                    lineHeight = 18.sp,
                    color = SuperappColors.Ink,
                )
            }
        }
        is DocBlockDto.Rule -> {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(vertical = 3.dp)
                    .height(1.dp)
                    .background(SuperappColors.BorderSubtle),
            )
        }
        is DocBlockDto.Image -> {
            val bmp = rememberLocalImage(block.localPath)
            Column(
                modifier = Modifier.fillMaxWidth(),
                horizontalAlignment = horizontalAlignFor(block.align),
            ) {
                val clickMod = if (interactive && !block.link.isNullOrBlank()) {
                    Modifier.clickable { store.openExternalUrl(block.link, panelId = panelId) }
                } else {
                    Modifier
                }
                if (bmp != null) {
                    val tinyUiIcon = (block.width ?: 999) <= 24 && (block.height ?: 999) <= 24
                    val shape = RoundedCornerShape(
                        when {
                            tinyUiIcon -> 0.dp
                            block.isAvatar -> 10.dp
                            else -> 6.dp
                        },
                    )
                    BoxWithConstraints(modifier = Modifier.fillMaxWidth()) {
                        val display = computeImageDisplaySize(
                            intrinsicWidthPx = bmp.width,
                            intrinsicHeightPx = bmp.height,
                            attrWidth = block.width,
                            attrHeight = block.height,
                            maxWidthDp = maxWidth.value,
                            maxHeightDp = 420f,
                        )
                        Image(
                            bitmap = bmp,
                            contentDescription = block.alt.ifBlank { "Image" },
                            contentScale = ContentScale.Fit,
                            modifier = Modifier
                                .align(
                                    when (block.align) {
                                        "center" -> Alignment.Center
                                        "right" -> Alignment.CenterEnd
                                        else -> Alignment.CenterStart
                                    },
                                )
                                .width(display.widthDp.dp)
                                .height(display.heightDp.dp)
                                .clip(shape)
                                .then(clickMod),
                        )
                    }
                } else if (block.failed) {
                    if (block.alt.isNotBlank()) {
                        Box(
                            modifier = Modifier
                                .clip(RoundedCornerShape(7.dp))
                                .background(SuperappColors.InsetBg)
                                .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(7.dp))
                                .then(clickMod)
                                .padding(horizontal = 9.dp, vertical = 5.dp),
                        ) {
                            Text(
                                text = block.alt,
                                fontSize = 11.sp,
                                color = SuperappColors.InkMuted,
                            )
                        }
                    }
                } else {
                    Box(
                        modifier = Modifier
                            .clip(RoundedCornerShape(7.dp))
                            .background(SuperappColors.InsetBg)
                            .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(7.dp))
                            .then(clickMod)
                            .padding(horizontal = 10.dp, vertical = 7.dp),
                    ) {
                        Text(
                            text = if (block.alt.isBlank()) "Loading image..." else "${block.alt} · loading...",
                            fontSize = 11.sp,
                            color = SuperappColors.InkMuted,
                        )
                    }
                }
            }
        }
        is DocBlockDto.Table -> {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(8.dp)),
            ) {
                if (block.headers.isNotEmpty()) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .background(SuperappColors.InsetBg)
                            .padding(horizontal = 8.dp, vertical = 6.dp),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        for (cell in block.headers) {
                            Box(modifier = Modifier.weight(1f)) {
                                RenderInlineSpans(
                                    panelId = panelId,
                                    spans = cell,
                                    fontSize = 12.sp,
                                    lineHeight = 16.sp,
                                    baseWeight = FontWeight.SemiBold,
                                    baseColor = SuperappColors.Ink,
                                    align = "left",
                                    interactive = interactive,
                                    store = store,
                                )
                            }
                        }
                    }
                }
                block.rows.forEachIndexed { ri, row ->
                    if (ri > 0 || block.headers.isNotEmpty()) {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(1.dp)
                                .background(SuperappColors.BorderSubtle),
                        )
                    }
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 8.dp, vertical = 6.dp),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        for (cell in row) {
                            Box(modifier = Modifier.weight(1f)) {
                                RenderInlineSpans(
                                    panelId = panelId,
                                    spans = cell,
                                    fontSize = 12.5.sp,
                                    lineHeight = 17.sp,
                                    baseWeight = FontWeight.Normal,
                                    baseColor = defaultInk,
                                    align = "left",
                                    interactive = interactive,
                                    store = store,
                                )
                            }
                        }
                    }
                }
            }
        }
        is DocBlockDto.Card -> {
            val bgColor = rgbColor(block.bg)
            val borderColor = rgbColor(block.border)
            val cardFg = if (block.bg != null) {
                val bgLuma = (((block.bg shr 16) and 0xFF) * 0.299 + ((block.bg shr 8) and 0xFF) * 0.587 + (block.bg and 0xFF) * 0.114)
                val cand = block.fg
                val candLuma = cand?.let { (((it shr 16) and 0xFF) * 0.299 + ((it shr 8) and 0xFF) * 0.587 + (it and 0xFF) * 0.114) }
                when {
                    cand != null && candLuma != null && kotlin.math.abs(bgLuma - candLuma) >= 110.0 -> rgbColor(cand)
                    bgLuma < 115.0 -> Color(0xFFF4F4F4)
                    else -> SuperappColors.Ink
                }
            } else {
                rgbColor(block.fg) ?: inheritedFg
            }
            val mw = block.maxWidthPx
            if (mw != null && mw <= 72 && block.blocks.size <= 1) {
                val side = mw.coerceIn(16, 72)
                val pad = block.paddingPx.coerceIn(0, 8)
                val total = (side + pad * 2).dp
                val shape = RoundedCornerShape(block.radiusPx.coerceAtMost(side / 2 + pad).dp)
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalAlignment = horizontalAlignFor(block.align),
                ) {
                    Box(
                        modifier = Modifier
                            .size(total)
                            .clip(shape)
                            .then(if (bgColor != null) Modifier.background(bgColor) else Modifier)
                            .then(if (borderColor != null) Modifier.border(1.dp, borderColor, shape) else Modifier)
                            .padding(pad.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        block.blocks.firstOrNull()?.let { inner ->
                            RenderDocBlock(
                                panelId = panelId,
                                block = inner,
                                mode = mode,
                                inheritedFg = cardFg,
                                isCompactWidth = true,
                                interactive = interactive,
                                store = store,
                            )
                        }
                    }
                }
            } else {
                val pad = block.paddingPx.coerceIn(12, 24).dp
                val rad = block.radiusPx.coerceIn(0, 22).dp
                val shape = RoundedCornerShape(rad)
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalAlignment = horizontalAlignFor(block.align),
                ) {
                    Column(
                        modifier = Modifier
                            .then(if (mw != null) Modifier.widthIn(max = mw.dp) else Modifier)
                            .fillMaxWidth()
                            .clip(shape)
                            .then(if (bgColor != null) Modifier.background(bgColor) else Modifier)
                            .then(if (borderColor != null) Modifier.border(1.dp, borderColor, shape) else Modifier)
                            .padding(pad),
                        horizontalAlignment = horizontalAlignFor(block.align),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        for (inner in block.blocks) {
                            RenderDocBlock(
                                panelId = panelId,
                                block = inner,
                                mode = mode,
                                inheritedFg = cardFg,
                                isCompactWidth = isCompactWidth,
                                interactive = interactive,
                                store = store,
                            )
                        }
                    }
                }
            }
        }
        is DocBlockDto.Columns -> {
            val isIconOrThumbCol = { col: List<DocBlockDto> ->
                col.size == 1 && (col[0] as? DocBlockDto.Image)?.let {
                    it.isAvatar || ((it.width ?: 999) <= 150 && (it.height ?: 0) <= 150)
                } == true
            }
            val isStepBadgeCol = { col: List<DocBlockDto> ->
                col.size == 2 &&
                    (col[0] as? DocBlockDto.Card)?.let { (it.maxWidthPx ?: 999) <= 32 } == true &&
                    (col[1] as? DocBlockDto.Paragraph)?.align == "center"
            }
            val isCompactRightCol = { col: List<DocBlockDto> ->
                col.size in 1..2 && col.all { b ->
                    b is DocBlockDto.Paragraph && b.align == "right"
                } && col.sumOf { b ->
                    (b as DocBlockDto.Paragraph).spans.sumOf { s ->
                        if (s is InlineSpanDto.Text) s.text.length else 0
                    }
                } in 1..48
            }
            val isStepBar = block.cols.size >= 2 && block.cols.all { isStepBadgeCol(it) }
            val allIconsOrThumbs = block.cols.size in 2..6 && block.cols.all { isIconOrThumbCol(it) }
            val hasFlexible = block.cols.any { !isIconOrThumbCol(it) && !isCompactRightCol(it) }
            val isMediaRow = !isStepBar && !allIconsOrThumbs && block.cols.any { isIconOrThumbCol(it) || isCompactRightCol(it) }
            val stack = !isStepBar && !allIconsOrThumbs && !isMediaRow && (isCompactWidth || block.cols.size > 3)
            if (stack) {
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    for (col in block.cols) {
                        Column(
                            modifier = Modifier.fillMaxWidth(),
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            for (inner in col) {
                                RenderDocBlock(
                                    panelId = panelId,
                                    block = inner,
                                    mode = mode,
                                    inheritedFg = inheritedFg,
                                    isCompactWidth = true,
                                    interactive = interactive,
                                    store = store,
                                )
                            }
                        }
                    }
                }
            } else {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .then(if (isMediaRow || isStepBar || allIconsOrThumbs) Modifier.padding(vertical = 5.dp) else Modifier),
                    horizontalArrangement = when {
                        allIconsOrThumbs -> Arrangement.spacedBy(12.dp, Alignment.CenterHorizontally)
                        isStepBar -> Arrangement.spacedBy(8.dp)
                        else -> Arrangement.spacedBy(12.dp)
                    },
                    verticalAlignment = if (isMediaRow || allIconsOrThumbs) Alignment.CenterVertically else Alignment.Top,
                ) {
                    for (col in block.cols) {
                        val icon = isIconOrThumbCol(col)
                        val rightVal = !icon && isCompactRightCol(col)
                        val expandRight = rightVal && !hasFlexible
                        Column(
                            modifier = if (icon || (rightVal && !expandRight)) Modifier else Modifier.weight(1f),
                            horizontalAlignment = when {
                                isStepBar || allIconsOrThumbs -> Alignment.CenterHorizontally
                                rightVal -> Alignment.End
                                else -> Alignment.Start
                            },
                            verticalArrangement = Arrangement.spacedBy(if (isMediaRow) 3.dp else 6.dp),
                        ) {
                            for (inner in col) {
                                RenderDocBlock(
                                    panelId = panelId,
                                    block = inner,
                                    mode = mode,
                                    inheritedFg = inheritedFg,
                                    isCompactWidth = true,
                                    interactive = interactive,
                                    store = store,
                                )
                            }
                        }
                    }
                }
            }
        }
        is DocBlockDto.ButtonLink -> {
            val hasFill = block.bg != null
            val fill = if (hasFill) rgbColor(block.bg) ?: SuperappColors.Ink else SuperappColors.Surface
            val textCol = if (hasFill) rgbColor(block.fg) ?: SuperappColors.InkInverse else SuperappColors.Ink
            val isLightFill = block.bg?.let { c ->
                val r = ((c shr 16) and 0xFF).toFloat()
                val g = ((c shr 8) and 0xFF).toFloat()
                val b = (c and 0xFF).toFloat()
                (0.299f * r + 0.587f * g + 0.114f * b) > 224f
            } == true
            val shape = RoundedCornerShape(if (block.fullWidth) 12.dp else 20.dp)
            Column(
                modifier = Modifier.fillMaxWidth().padding(vertical = 3.dp),
                horizontalAlignment = horizontalAlignFor(block.align),
            ) {
                Box(
                    modifier = Modifier
                        .then(if (block.fullWidth) Modifier.fillMaxWidth() else Modifier)
                        .clip(shape)
                        .background(fill)
                        .then(
                            if (!hasFill) {
                                Modifier.border(1.dp, SuperappColors.BorderFocused, shape)
                            } else if (isLightFill) {
                                Modifier.border(1.dp, SuperappColors.Border, shape)
                            } else {
                                Modifier
                            }
                        )
                        .then(
                            if (interactive) {
                                Modifier.clickable { store.openExternalUrl(block.href, panelId = panelId) }
                            } else {
                                Modifier
                            }
                        )
                        .padding(
                            horizontal = if (block.fullWidth) 16.dp else 18.dp,
                            vertical = if (block.fullWidth) 11.dp else 8.dp,
                        ),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = block.label,
                        color = textCol,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
        }
    }
}

@Composable
private fun RenderInlineSpans(
    panelId: Long,
    spans: List<InlineSpanDto>,
    fontSize: androidx.compose.ui.unit.TextUnit,
    lineHeight: androidx.compose.ui.unit.TextUnit,
    baseWeight: FontWeight,
    baseColor: Color,
    align: String,
    interactive: Boolean,
    store: CoreStore,
) {
    val inlineContents = remember(panelId, spans, interactive) {
        val map = mutableMapOf<String, InlineTextContent>()
        spans.forEachIndexed { idx, span ->
            if (span is InlineSpanDto.InlineImage && !span.localPath.isNullOrBlank()) {
                val id = "iimg_$idx"
                val wSp = span.width.coerceIn(14, 180).sp
                val hSp = span.height.coerceIn(14, 96).sp
                map[id] = InlineTextContent(
                    placeholder = Placeholder(
                        width = wSp,
                        height = hSp,
                        placeholderVerticalAlign = PlaceholderVerticalAlign.TextCenter,
                    ),
                ) {
                    val bmp = rememberLocalImage(span.localPath)
                    val clickMod = if (interactive && !span.link.isNullOrBlank()) {
                        Modifier.clickable { store.openExternalUrl(span.link, panelId = panelId) }
                    } else {
                        Modifier
                    }
                    if (bmp != null) {
                        Image(
                            bitmap = bmp,
                            contentDescription = span.alt.ifBlank { "Image" },
                            contentScale = ContentScale.Fit,
                            modifier = Modifier
                                .clip(RoundedCornerShape(3.dp))
                                .then(clickMod),
                        )
                    } else {
                        Text(
                            text = if (span.alt.isNotBlank()) "[${span.alt}]" else "[img]",
                            fontSize = 10.sp,
                            color = SuperappColors.InkMuted,
                            modifier = clickMod,
                        )
                    }
                }
            }
        }
        map
    }

    val annotated = remember(panelId, spans, baseColor, baseWeight, interactive) {
        buildAnnotatedString {
            spans.forEachIndexed { idx, span ->
                when (span) {
                    is InlineSpanDto.LineBreak -> append("\n")
                    is InlineSpanDto.InlineImage -> {
                        val altText = if (span.alt.isNotBlank()) "[${span.alt}]" else "…"
                        if (!span.localPath.isNullOrBlank()) {
                            appendInlineContent("iimg_$idx", altText)
                        } else if (span.failed) {
                            if (span.alt.isNotBlank()) append(span.alt)
                        } else {
                            append(altText)
                        }
                    }
                    is InlineSpanDto.Text -> {
                        val ink = rgbColor(span.color) ?: baseColor
                        val dec = when {
                            span.strike && (span.underline || span.link != null) ->
                                TextDecoration.combine(
                                    listOf(TextDecoration.LineThrough, TextDecoration.Underline),
                                )
                            span.strike -> TextDecoration.LineThrough
                            span.underline || span.link != null -> TextDecoration.Underline
                            else -> TextDecoration.None
                        }
                        val style = SpanStyle(
                            color = ink,
                            fontWeight = if (span.bold) FontWeight.SemiBold else baseWeight,
                            fontStyle = if (span.italic) FontStyle.Italic else FontStyle.Normal,
                            textDecoration = dec,
                            fontFamily = if (span.code) SuperappColors.Mono else SuperappColors.Sans,
                            background = if (span.code) SuperappColors.InsetBg else Color.Unspecified,
                        )
                        if (interactive && !span.link.isNullOrBlank()) {
                            val href = span.link
                            pushLink(
                                LinkAnnotation.Clickable(
                                    tag = "url",
                                    styles = TextLinkStyles(style = style),
                                    linkInteractionListener = {
                                        store.openExternalUrl(href, panelId = panelId)
                                    },
                                ),
                            )
                            append(span.text)
                            pop()
                        } else {
                            val start = length
                            append(span.text)
                            addStyle(style, start, length)
                        }
                    }
                }
            }
        }
    }

    BasicText(
        text = annotated,
        modifier = Modifier.fillMaxWidth(),
        inlineContent = inlineContents,
        style = TextStyle(
            color = baseColor,
            fontSize = fontSize,
            lineHeight = lineHeight,
            fontWeight = baseWeight,
            fontFamily = SuperappColors.Sans,
            textAlign = textAlignFor(align),
        ),
    )
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun AttachmentsStrip(
    panelId: Long,
    messageId: String,
    attachments: List<AttachmentChipDto>,
    interactive: Boolean,
    store: CoreStore,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 6.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(SuperappColors.BorderSubtle),
        )
        FlowRow(
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            for (att in attachments) {
                val shape = RoundedCornerShape(7.dp)
                Box(
                    modifier = Modifier
                        .clip(shape)
                        .background(SuperappColors.Surface)
                        .border(1.dp, SuperappColors.Border, shape)
                        .then(
                            if (interactive) {
                                Modifier.clickable {
                                    store.clickAttachment(panelId, messageId, att.id)
                                }
                            } else {
                                Modifier
                            }
                        )
                        .padding(horizontal = 10.dp, vertical = 6.dp),
                ) {
                    Text(
                        text = "${att.filename} · ${formatByteSize(att.sizeBytes)} ${if (att.downloaded) "↗" else "↓"}",
                        fontSize = 11.5.sp,
                        color = SuperappColors.Ink,
                    )
                }
            }
        }
    }
}
