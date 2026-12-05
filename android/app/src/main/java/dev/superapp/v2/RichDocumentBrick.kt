/**
 * Native Jetpack Compose GPU renderer for `BrickDto.RichDocument` (Omamail-based
 * Reader & Original View, zero WebView, 120 FPS Overview-safe) and received email
 * `AttachmentsStrip`.
 */
package dev.superapp.v2

import android.graphics.BitmapFactory
import android.util.LruCache
import androidx.compose.foundation.AndroidEmbeddedExternalSurface
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.InlineTextContent
import androidx.compose.foundation.text.appendInlineContent
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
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
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.File
import kotlin.math.pow

// =============================================================================
// Local Image Decoding & Cache
// =============================================================================

private object LocalBitmapCache {
    // Byte-bounded 8 MiB decoded image cache (prevents OOM across rich newsletters).
    private val cache = object : LruCache<String, ImageBitmap>(8 * 1024 * 1024) {
        override fun sizeOf(key: String, value: ImageBitmap): Int =
            (value.width * value.height * 4).coerceAtLeast(1)
    }

    // Content-addressed cache files that exist on disk but failed BitmapFactory decode
    // (e.g., SVG/corrupt blobs) so we transition cleanly to Failed instead of staying stuck loading.
    private val failedPaths = LruCache<String, Boolean>(256)

    fun get(path: String): ImageBitmap? = cache.get(path)

    fun put(path: String, bmp: ImageBitmap) {
        failedPaths.remove(path)
        cache.put(path, bmp)
    }

    fun isKnownFailed(path: String): Boolean = failedPaths.get(path) == true

    fun markFailed(path: String) {
        failedPaths.put(path, true)
    }
}

private sealed interface DecodedImageState {
    data object Loading : DecodedImageState
    data class Ready(val bitmap: ImageBitmap) : DecodedImageState
    data object Failed : DecodedImageState
}

private sealed interface DecodeResult {
    data class Ok(val bitmap: ImageBitmap) : DecodeResult
    data object CorruptOrUnsupported : DecodeResult
    data object Missing : DecodeResult
}

private fun decodeSampledBitmap(path: String, maxDimPx: Int = 1200): DecodeResult {
    val f = File(path)
    if (!f.exists()) return DecodeResult.Missing
    if (f.length() <= 0L) return DecodeResult.CorruptOrUnsupported
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeFile(path, bounds)
    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return DecodeResult.CorruptOrUnsupported
    var sample = 1
    val longest = maxOf(bounds.outWidth, bounds.outHeight)
    while (longest / sample > maxDimPx) {
        sample *= 2
    }
    val opts = BitmapFactory.Options().apply { inSampleSize = sample }
    val bmp = BitmapFactory.decodeFile(path, opts)?.asImageBitmap()
    return if (bmp != null) DecodeResult.Ok(bmp) else DecodeResult.CorruptOrUnsupported
}

@Composable
private fun rememberLocalImageState(path: String?): DecodedImageState {
    // All LocalBitmapCache reads & writes stay strictly on the Main thread (zero IO-thread LRU race).
    var state by remember(path) {
        val initial = if (path.isNullOrBlank()) {
            DecodedImageState.Loading
        } else {
            val cached = LocalBitmapCache.get(path)
            when {
                cached != null -> DecodedImageState.Ready(cached)
                LocalBitmapCache.isKnownFailed(path) -> DecodedImageState.Failed
                else -> DecodedImageState.Loading
            }
        }
        mutableStateOf<DecodedImageState>(initial)
    }
    LaunchedEffect(path) {
        if (path.isNullOrBlank() || state !is DecodedImageState.Loading) return@LaunchedEffect
        val outcome = withContext(Dispatchers.IO) {
            decodeSampledBitmap(path)
        }
        state = when (outcome) {
            is DecodeResult.Ok -> {
                LocalBitmapCache.put(path, outcome.bitmap)
                DecodedImageState.Ready(outcome.bitmap)
            }
            DecodeResult.CorruptOrUnsupported -> {
                LocalBitmapCache.markFailed(path)
                DecodedImageState.Failed
            }
            DecodeResult.Missing -> {
                // Do not poison failedPaths when the file is absent on disk (e.g. pruned cache).
                DecodedImageState.Failed
            }
        }
    }
    return state
}

// =============================================================================
// Pure Testable Layout, Contrast & Sizing Helpers (matches Desktop render_rich)
// =============================================================================

internal data class ImageDisplayDp(val widthDp: Float, val heightDp: Float)

internal sealed interface RichColKind {
    data class Icon(val sizeDp: Float) : RichColKind
    data class Thumbnail(val widthDp: Float) : RichColKind
    data class CompactLead(val widthDp: Float) : RichColKind
    data object StepBadge : RichColKind
    data object CompactRight : RichColKind
    data object Flexible : RichColKind
}

internal data class TableLayoutSpec(
    val colCount: Int,
    val colWidthsDp: List<Float>,
    val needsHorizontalScroll: Boolean,
)

private val BR_TAG_REGEX = Regex("(?i)<br\\s*/?>")
private val WHITESPACE_REGEX = Regex("\\s+")

internal fun sanitizeImageAlt(alt: String): String =
    alt.replace(BR_TAG_REGEX, " ").replace(WHITESPACE_REGEX, " ").trim()

internal fun srgbLuminance(hex: Long): Double {
    fun channel(shift: Int): Double {
        val v = ((hex shr shift) and 0xFFL).toDouble() / 255.0
        return if (v <= 0.03928) v / 12.92 else ((v + 0.055) / 1.055).pow(2.4)
    }
    return 0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

internal fun wcagContrast(a: Long, b: Long): Double {
    val la = srgbLuminance(a)
    val lb = srgbLuminance(b)
    val hi = maxOf(la, lb)
    val lo = minOf(la, lb)
    return (hi + 0.05) / (lo + 0.05)
}

private fun String.charCount(): Int = codePointCount(0, length)

/**
 * Guarantees WCAG >= 4.5:1 readable ink on ANY 24-bit RGB email card or button surface.
 * Preserves high-contrast author colors, prefers brand `#F4F4F4`/`#111111` by true WCAG contrast
 * ratio (exact crossover at L ≈ 0.179 rather than 0.22), and steps to `#FFFFFF`/`#000000` in the
 * narrow mid-grey band (`#757575`–`#7B7B7B`) where neither off-white nor off-black reaches 4.5:1.
 */
internal fun ensureContrastHex(surfaceBg: Long, candidate: Long?): Long {
    val bg = surfaceBg and 0xFFFFFFL
    if (candidate != null) {
        val c = candidate and 0xFFFFFFL
        if (wcagContrast(bg, c) >= 4.5) {
            return c
        }
    }
    val lightContrast = wcagContrast(bg, 0xF4F4F4L)
    val darkContrast = wcagContrast(bg, 0x111111L)
    if (lightContrast >= darkContrast && lightContrast >= 4.5) return 0xF4F4F4L
    if (darkContrast > lightContrast && darkContrast >= 4.5) return 0x111111L
    return if (wcagContrast(bg, 0xFFFFFFL) >= wcagContrast(bg, 0x000000L)) 0xFFFFFFL else 0x000000L
}

internal fun isDarkSurface(surfaceBg: Long): Boolean {
    val bg = surfaceBg and 0xFFFFFFL
    return wcagContrast(bg, 0xF4F4F4L) > wcagContrast(bg, 0x111111L)
}

private fun surfaceSecondaryInk(surfaceBg: Long): Color {
    val preferred = if (isDarkSurface(surfaceBg)) 0xBDBDBDL else 0x525252L
    return Color(0xFF000000L or ensureContrastHex(surfaceBg, preferred))
}

private fun surfaceMutedInk(surfaceBg: Long): Color {
    val preferred = if (isDarkSurface(surfaceBg)) 0xA8A8A8L else 0x737373L
    return Color(0xFF000000L or ensureContrastHex(surfaceBg, preferred))
}

private fun surfaceSubtleBorder(surfaceBg: Long): Color =
    if (isDarkSurface(surfaceBg)) Color(0xFF3A3A3A) else SuperappColors.BorderSubtle

internal fun surfaceCodeBgHex(surfaceBg: Long): Long =
    if (isDarkSurface(surfaceBg)) 0x2B2B2BL else 0xF5F5F5L

private fun surfaceCodeBg(surfaceBg: Long): Color = Color(0xFF000000L or surfaceCodeBgHex(surfaceBg))

private fun Color.toRgbHex24(): Long {
    val r = (red * 255f + 0.5f).toLong().coerceIn(0L, 255L)
    val g = (green * 255f + 0.5f).toLong().coerceIn(0L, 255L)
    val b = (blue * 255f + 0.5f).toLong().coerceIn(0L, 255L)
    return (r shl 16) or (g shl 8) or b
}

internal fun resolveInlineSpanInkHex(
    surfaceBgHex: Long,
    baseColorHex: Long,
    spanColor: Long?,
    isCode: Boolean,
): Long = if (isCode) {
    ensureContrastHex(surfaceCodeBgHex(surfaceBgHex), spanColor ?: baseColorHex)
} else if (spanColor != null) {
    ensureContrastHex(surfaceBgHex, spanColor)
} else {
    baseColorHex and 0xFFFFFFL
}

internal fun spansPlainText(spans: List<InlineSpanDto>): String {
    if (spans.isEmpty()) return ""
    val sb = StringBuilder()
    for (s in spans) {
        when (s) {
            is InlineSpanDto.Text -> sb.append(s.text)
            is InlineSpanDto.InlineImage -> {
                val clean = sanitizeImageAlt(s.alt)
                if (clean.isNotEmpty()) sb.append(clean)
            }
            is InlineSpanDto.Swatch -> {}
            is InlineSpanDto.Badge -> sb.append(s.text)
            is InlineSpanDto.LineBreak -> sb.append('\n')
        }
    }
    return sb.toString()
}

internal fun classifyRichColumn(blocks: List<DocBlockDto>): RichColKind {
    if (blocks.size == 1) {
        val img = blocks[0] as? DocBlockDto.Image
        if (img != null) {
            val w = img.width
            val h = img.height
            if (img.isAvatar || (w != null && w <= 60 && (h == null || h <= 60))) {
                val side = (w ?: h)?.toFloat()?.coerceIn(24f, 56f) ?: 40f
                return RichColKind.Icon(side)
            }
            if (w != null && w <= 160 && (h == null || h <= 160)) {
                return RichColKind.Thumbnail(w.toFloat().coerceIn(56f, 136f))
            }
        }
    }
    if (blocks.size == 2) {
        val card = blocks[0] as? DocBlockDto.Card
        val para = blocks[1] as? DocBlockDto.Paragraph
        if (card?.maxWidthPx != null && card.maxWidthPx <= 32 && para?.align == "center") {
            return RichColKind.StepBadge
        }
    }
    if (blocks.size in 1..2 && blocks.all { it is DocBlockDto.Paragraph && it.align == "right" }) {
        val chars = blocks.sumOf { b ->
            spansPlainText((b as DocBlockDto.Paragraph).spans).charCount()
        }
        if (chars in 1..48) {
            return RichColKind.CompactRight
        }
    }
    return RichColKind.Flexible
}

internal fun classifyRichColumns(
    cols: List<List<DocBlockDto>>,
    availWidthDp: Float,
): List<RichColKind> {
    val kinds = cols.map { classifyRichColumn(it) }.toMutableList()
    if (cols.size in 2..3 && kinds[0] is RichColKind.Flexible) {
        val c0 = cols[0]
        // Pattern 1: Leading compact metric/count column (e.g. `3.2k | Title+Msg+Tag | Ongoing`).
        val p0 = c0.singleOrNull() as? DocBlockDto.Paragraph
        if (p0 != null && p0.align == "left" &&
            p0.spans.none { it is InlineSpanDto.LineBreak || it is InlineSpanDto.InlineImage }
        ) {
            val chars = spansPlainText(p0.spans).trim().charCount()
            val hasRichFlexSibling = cols.drop(1).zip(kinds.drop(1)).any { (col, k) ->
                k is RichColKind.Flexible && (
                    col.size >= 2 || col.any { b ->
                        when (b) {
                            is DocBlockDto.Paragraph -> spansPlainText(b.spans).charCount() > 16
                            is DocBlockDto.Heading -> spansPlainText(b.spans).charCount() > 16
                            else -> true
                        }
                    }
                    )
            }
            if (chars in 1..8 && hasRichFlexSibling) {
                kinds[0] = RichColKind.CompactLead(50f)
                return kinds
            }
        }
        // Pattern 2: Compact heading paired with a right-aligned legend/metadata line.
        if (cols.size == 2 && (kinds[1] is RichColKind.Flexible || kinds[1] is RichColKind.CompactRight)) {
            val h0 = c0.singleOrNull() as? DocBlockDto.Heading
            val p1 = cols[1].singleOrNull() as? DocBlockDto.Paragraph
            if (h0 != null && p1 != null && p1.align == "right") {
                val hChars = spansPlainText(h0.spans).trim().charCount()
                val pChars = spansPlainText(p1.spans).trim().charCount()
                val pHasSwatches = p1.spans.any { it is InlineSpanDto.Swatch }
                if (hChars in 1..28 && (pChars > 20 || pHasSwatches)) {
                    val leadW = (hChars * 8.5f + 18f).coerceIn(96f, (availWidthDp * 0.42f).coerceAtLeast(110f))
                    kinds[0] = RichColKind.CompactLead(leadW)
                    kinds[1] = RichColKind.Flexible
                }
            }
        }
    }
    return kinds
}

internal fun computeCompactRightMaxWidthDp(
    blocks: List<DocBlockDto>,
    availWidthDp: Float,
): Float {
    var hasBadge = false
    val maxLineChars = blocks.maxOfOrNull { b ->
        when (b) {
            is DocBlockDto.Paragraph -> {
                if (b.spans.any { it is InlineSpanDto.Badge }) hasBadge = true
                spansPlainText(b.spans).lines().maxOfOrNull { it.charCount() } ?: 0
            }
            is DocBlockDto.Heading -> {
                if (b.spans.any { it is InlineSpanDto.Badge }) hasBadge = true
                spansPlainText(b.spans).lines().maxOfOrNull { it.charCount() } ?: 0
            }
            else -> 0
        }
    } ?: 0
    val badgePad = if (hasBadge) 18f else 0f
    val est = maxLineChars * 8.4f + 16f + badgePad
    val upper = (availWidthDp * 0.46f).coerceAtLeast(100f)
    return est.coerceIn(52f, upper)
}

internal fun effectiveThumbWidthDp(
    rawWidthDp: Float,
    availWidthDp: Float,
    hasCompactRight: Boolean = false,
): Float {
    val share = if (hasCompactRight) 0.28f else 0.36f
    val cap = (availWidthDp * share).coerceIn(56f, 136f)
    return rawWidthDp.coerceIn(56f, cap)
}

internal fun shouldStackColumns(
    colKinds: List<RichColKind>,
    availWidthDp: Float,
    compactMaxWidths: List<Float> = emptyList(),
): Boolean {
    if (colKinds.size <= 1) return false
    val isStepBar = colKinds.size >= 2 && colKinds.all { it is RichColKind.StepBadge }
    val allIconsOrThumbs = colKinds.size >= 2 &&
        colKinds.all { it is RichColKind.Icon || it is RichColKind.Thumbnail }
    if (allIconsOrThumbs) return false
    if (isStepBar) return availWidthDp < 240f

    val isHeadingLegendRow = colKinds.size == 2 &&
        colKinds[0] is RichColKind.CompactLead &&
        (colKinds[0] as RichColKind.CompactLead).widthDp >= 80f &&
        colKinds[1] is RichColKind.Flexible
    if (isHeadingLegendRow) return availWidthDp < 440f

    val isMediaOrKvRow = colKinds.any {
        it is RichColKind.Icon || it is RichColKind.Thumbnail ||
            it is RichColKind.CompactLead || it is RichColKind.CompactRight
    }
    if (isMediaOrKvRow) {
        if (availWidthDp < 200f) return true
        val hasFlexible = colKinds.any { it is RichColKind.Flexible || it is RichColKind.StepBadge }
        val hasCompactRight = colKinds.any { it is RichColKind.CompactRight }
        val isTransactionRow = colKinds.size == 3 &&
            colKinds[0] is RichColKind.Icon &&
            colKinds[2] is RichColKind.CompactRight
        val isListItemRow = colKinds.size == 3 &&
            colKinds[0] is RichColKind.CompactLead &&
            colKinds[1] is RichColKind.Flexible &&
            colKinds[2] is RichColKind.CompactRight
        val isKvRow = colKinds.size == 2 &&
            colKinds[0] is RichColKind.Flexible &&
            colKinds[1] is RichColKind.CompactRight
        val gapDp = if (isTransactionRow || isListItemRow || isKvRow) 10f else 12f
        val fixedSum = colKinds.mapIndexed { ci, k ->
            when (k) {
                is RichColKind.Icon -> k.sizeDp
                is RichColKind.Thumbnail -> effectiveThumbWidthDp(k.widthDp, availWidthDp, hasCompactRight)
                is RichColKind.CompactLead -> k.widthDp
                is RichColKind.CompactRight -> if (hasFlexible) (compactMaxWidths.getOrNull(ci) ?: 80f) else 0f
                else -> 0f
            }
        }.sum()
        val weightedCount = colKinds.count {
            it is RichColKind.Flexible || it is RichColKind.StepBadge ||
                (!hasFlexible && it is RichColKind.CompactRight)
        }
        val gaps = gapDp * (colKinds.size - 1)
        val minPerWeighted = when {
            weightedCount >= 2 -> 96f
            hasFlexible -> 88f
            else -> 72f
        }
        if (colKinds.size > 3 && weightedCount >= 2 && availWidthDp < 440f) return true
        if (weightedCount > 0 && fixedSum + gaps + weightedCount * minPerWeighted > availWidthDp) return true
        return false
    }

    return when {
        colKinds.size > 3 -> true
        colKinds.size == 3 -> availWidthDp < 460f
        else -> availWidthDp < 340f
    }
}

/**
 * Pure aspect-preserving display sizing for mail images: never upscales small logos/icons
 * to full width, caps avatars cleanly even without HTML width/height attributes, and scales
 * oversized banners/photos smoothly within [maxWidthDp] × [maxHeightDp].
 */
internal fun computeImageDisplaySize(
    intrinsicWidthPx: Int,
    intrinsicHeightPx: Int,
    attrWidth: Int?,
    attrHeight: Int?,
    maxWidthDp: Float,
    maxHeightDp: Float = 320f,
    density: Float = 1f,
    isAvatar: Boolean = false,
): ImageDisplayDp {
    val safeMaxW = maxWidthDp.coerceAtLeast(12f)
    val safeMaxH = maxHeightDp.coerceAtLeast(12f)
    val safeDensity = density.coerceAtLeast(0.5f)
    val aw = attrWidth?.takeIf { it > 0 }
    val ah = attrHeight?.takeIf { it > 0 }
    val hasIntrinsic = intrinsicWidthPx > 0 && intrinsicHeightPx > 0

    if (isAvatar && (aw == null || ah == null)) {
        val rawSide = (aw ?: ah)?.toFloat()
            ?: if (hasIntrinsic) minOf(intrinsicWidthPx, intrinsicHeightPx).toFloat() / safeDensity else 40f
        val side = rawSide.coerceIn(24f, 56f).coerceAtMost(minOf(safeMaxW, safeMaxH))
        return ImageDisplayDp(widthDp = side, heightDp = side)
    }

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
    val minSideW = minOf(12f, safeMaxW)
    val minSideH = minOf(12f, safeMaxH)
    return ImageDisplayDp(
        widthDp = (naturalW * scale).coerceAtLeast(minSideW),
        heightDp = (naturalH * scale).coerceAtLeast(minSideH),
    )
}

internal fun computeInlineImageSizeDp(
    width: Int,
    height: Int,
    maxWidthDp: Float = 160f,
    maxHeightDp: Float = 44f,
): ImageDisplayDp {
    return when {
        width > 0 && height > 0 -> {
            val wf = width.toFloat()
            val hf = height.toFloat()
            val scale = minOf(maxWidthDp / wf, maxHeightDp / hf, 1f)
            val w = wf * scale
            val h = hf * scale
            val minBoost = if (minOf(w, h) < 14f) (14f / minOf(w, h)).coerceAtMost(minOf(maxWidthDp / w, maxHeightDp / h)) else 1f
            ImageDisplayDp(
                widthDp = (w * minBoost).coerceIn(14f, maxWidthDp),
                heightDp = (h * minBoost).coerceIn(14f, maxHeightDp),
            )
        }
        width > 0 -> {
            val w = width.toFloat().coerceIn(14f, maxWidthDp)
            ImageDisplayDp(widthDp = w, heightDp = minOf(w, 20f).coerceAtLeast(14f))
        }
        height > 0 -> {
            val h = height.toFloat().coerceIn(14f, maxHeightDp)
            ImageDisplayDp(widthDp = h, heightDp = h)
        }
        else -> ImageDisplayDp(widthDp = 18f, heightDp = 18f)
    }
}

internal fun computeTableColumnWidthsDp(
    headers: List<List<InlineSpanDto>>,
    rows: List<List<List<InlineSpanDto>>>,
    availWidthDp: Float,
): TableLayoutSpec {
    val colCount = maxOf(headers.size, rows.maxOfOrNull { it.size } ?: 0)
    if (colCount == 0) {
        return TableLayoutSpec(colCount = 0, colWidthsDp = emptyList(), needsHorizontalScroll = false)
    }
    val safeAvail = availWidthDp.coerceAtLeast(160f)
    val isSwatchCol = BooleanArray(colCount) { ci ->
        val hdrEmpty = headers.getOrNull(ci).isNullOrEmpty()
        hdrEmpty && rows.isNotEmpty() && rows.all { row ->
            val cell = row.getOrNull(ci).orEmpty()
            cell.size == 1 && cell[0] is InlineSpanDto.Swatch
        }
    }
    val charEsts = IntArray(colCount) { 4 }

    fun observe(colIndex: Int, spans: List<InlineSpanDto>) {
        if (colIndex !in 0 until colCount || isSwatchCol[colIndex]) return
        val txt = spansPlainText(spans).trim()
        val longest = txt.lines().maxOfOrNull { it.charCount() } ?: 0
        val capped = longest.coerceIn(4, 34)
        if (capped > charEsts[colIndex]) {
            charEsts[colIndex] = capped
        }
    }

    headers.forEachIndexed { ci, cell -> observe(ci, cell) }
    for (row in rows) {
        row.forEachIndexed { ci, cell -> observe(ci, cell) }
    }

    val minWidths = (0 until colCount).map { ci ->
        if (isSwatchCol[ci]) 28f else (charEsts[ci] * 7.0f + 20f).coerceIn(48f, 210f)
    }
    val totalMin = minWidths.sum()
    if (totalMin <= safeAvail) {
        val weights = (0 until colCount).map { ci ->
            if (isSwatchCol[ci]) 0f else charEsts[ci].toDouble().pow(0.75).toFloat()
        }
        val totalWeight = weights.sum().coerceAtLeast(1f)
        val extra = (safeAvail - totalMin).coerceAtLeast(0f)
        val fitted = minWidths.indices.map { ci ->
            if (isSwatchCol[ci]) 28f else minWidths[ci] + extra * (weights[ci] / totalWeight)
        }
        return TableLayoutSpec(
            colCount = colCount,
            colWidthsDp = fitted,
            needsHorizontalScroll = false,
        )
    }

    val scrollWidths = (0 until colCount).map { ci ->
        if (isSwatchCol[ci]) 28f else (charEsts[ci] * 7.4f + 22f).coerceIn(56f, 220f)
    }
    return TableLayoutSpec(
        colCount = colCount,
        colWidthsDp = scrollWidths,
        needsHorizontalScroll = true,
    )
}

internal fun formatByteSize(bytes: Long): String = when {
    bytes < 1024L -> "$bytes B"
    bytes < 1024L * 1024L -> "${bytes / 1024L} KB"
    else -> String.format(java.util.Locale.US, "%.1f MB", bytes.toDouble() / (1024.0 * 1024.0))
}

private fun DocBlockDto.isVisiblyEmpty(): Boolean = when (this) {
    is DocBlockDto.Card -> {
        val isSmallBadge = maxWidthPx != null && maxWidthPx <= 72 && blocks.size <= 1
        if (isSmallBadge) {
            bg == null && border == null && blocks.all { it.isVisiblyEmpty() }
        } else {
            blocks.all { it.isVisiblyEmpty() }
        }
    }
    else -> false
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

// =============================================================================
// RichDocument Composable Entry Point
// =============================================================================

@Composable
internal fun RichDocumentBrick(
    panelId: Long,
    doc: RichDocDto,
    isCompactWidth: Boolean,
    interactive: Boolean,
    store: CoreStore,
    surfaceBgHex: Long = 0xFFFFFFL,
    idPrefix: String = "doc",
) {
    val content: @Composable () -> Unit = {
        BoxWithConstraints(modifier = Modifier.fillMaxWidth()) {
            val rootWidthDp = maxWidth.value.coerceAtLeast(140f)
            val visibleBlocks = remember(doc.blocks) { doc.blocks.filterNot { it.isVisiblyEmpty() } }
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
                visibleBlocks.forEachIndexed { idx, block ->
                    RenderDocBlock(
                        panelId = panelId,
                        blockId = "p$panelId-$idPrefix-b$idx",
                        block = block,
                        mode = doc.mode,
                        availWidthDp = rootWidthDp,
                        surfaceBgHex = surfaceBgHex,
                        inheritedFg = null,
                        cardDepth = 0,
                        fillWidth = true,
                        compactParagraph = false,
                        interactive = interactive,
                        store = store,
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

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun RenderDocBlock(
    panelId: Long,
    blockId: String,
    block: DocBlockDto,
    mode: String,
    availWidthDp: Float,
    surfaceBgHex: Long,
    inheritedFg: Color?,
    cardDepth: Int,
    fillWidth: Boolean,
    compactParagraph: Boolean,
    interactive: Boolean,
    store: CoreStore,
) {
    if (block.isVisiblyEmpty()) return
    val defaultInk = inheritedFg ?: Color(0xFF000000L or ensureContrastHex(surfaceBgHex, null))
    when (block) {
        is DocBlockDto.Heading -> {
            val (size, weight, topPad) = when (block.level) {
                1 -> Triple(20.sp, FontWeight.SemiBold, 5.dp)
                2 -> Triple(17.sp, FontWeight.SemiBold, 6.dp)
                3 -> Triple(15.sp, FontWeight.SemiBold, 4.dp)
                else -> Triple(13.5.sp, FontWeight.Medium, 3.dp)
            }
            Box(
                modifier = Modifier
                    .then(if (fillWidth) Modifier.fillMaxWidth() else Modifier)
                    .padding(top = topPad),
            ) {
                RenderInlineSpans(
                    panelId = panelId,
                    spans = block.spans,
                    fontSize = size,
                    lineHeight = size * 1.3f,
                    baseWeight = weight,
                    surfaceBgHex = surfaceBgHex,
                    baseColor = defaultInk,
                    align = block.align,
                    fillWidth = fillWidth,
                    interactive = interactive,
                    store = store,
                )
            }
        }
        is DocBlockDto.Paragraph -> {
            val singleBadge = block.spans.singleOrNull() as? InlineSpanDto.Badge
            if (singleBadge != null) {
                val badgeBg = Color(0xFF000000L or (singleBadge.bg and 0xFFFFFFL))
                val badgeInk = Color(0xFF000000L or ensureContrastHex(singleBadge.bg, singleBadge.color))
                val shape = RoundedCornerShape(7.dp)
                val pill: @Composable () -> Unit = {
                    Box(
                        modifier = Modifier
                            .clip(shape)
                            .background(badgeBg)
                            .padding(horizontal = 8.dp, vertical = 2.5.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = singleBadge.text,
                            fontSize = 11.5.sp,
                            fontWeight = FontWeight.Medium,
                            color = badgeInk,
                            maxLines = 1,
                        )
                    }
                }
                if (fillWidth) {
                    Column(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalAlignment = horizontalAlignFor(block.align),
                    ) {
                        pill()
                    }
                } else {
                    pill()
                }
            } else {
                val fontSize = if (compactParagraph) 11.5.sp else 14.sp
                val lineHeight = if (compactParagraph) 15.5.sp else 21.sp
                RenderInlineSpans(
                    panelId = panelId,
                    spans = block.spans,
                    fontSize = fontSize,
                    lineHeight = lineHeight,
                    baseWeight = FontWeight.Normal,
                    surfaceBgHex = surfaceBgHex,
                    baseColor = defaultInk,
                    align = block.align,
                    fillWidth = fillWidth,
                    truncate = block.truncate,
                    interactive = interactive,
                    store = store,
                )
            }
        }
        is DocBlockDto.Quote -> {
            val isCollapsible = block.collapsedLabel != null
            val quoteInk = surfaceSecondaryInk(surfaceBgHex)
            val barColor = if (isDarkSurface(surfaceBgHex)) Color(0xFF555555) else SuperappColors.BorderPreview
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
                    DisableSelection {
                        Box(
                            modifier = Modifier
                                .clip(RoundedCornerShape(6.dp))
                                .background(if (isDarkSurface(surfaceBgHex)) Color(0xFF262626) else SuperappColors.InsetBg)
                                .border(1.dp, surfaceSubtleBorder(surfaceBgHex), RoundedCornerShape(6.dp))
                                .then(
                                    if (interactive) {
                                        Modifier.clickable {
                                            store.toggleRichQuote(panelId, block.toggleId)
                                        }
                                    } else {
                                        Modifier
                                    },
                                )
                                .padding(horizontal = 10.dp, vertical = 6.dp),
                        ) {
                            Text(
                                text = label,
                                fontSize = 11.5.sp,
                                color = quoteInk,
                            )
                        }
                    }
                }
                if (block.expanded || !isCollapsible) {
                    val innerBlocks = remember(block.blocks) { block.blocks.filterNot { it.isVisiblyEmpty() } }
                    val innerAvail = (availWidthDp - 12f).coerceAtLeast(100f)
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .drawBehind {
                                drawRoundRect(
                                    color = barColor,
                                    topLeft = Offset(0f, 2.dp.toPx()),
                                    size = Size(2.5.dp.toPx(), (size.height - 4.dp.toPx()).coerceAtLeast(0f)),
                                    cornerRadius = CornerRadius(2.dp.toPx(), 2.dp.toPx()),
                                )
                            }
                            .padding(start = 12.dp),
                        verticalArrangement = Arrangement.spacedBy(7.dp),
                    ) {
                        innerBlocks.forEachIndexed { qi, inner ->
                            RenderDocBlock(
                                panelId = panelId,
                                blockId = "$blockId-q$qi",
                                block = inner,
                                mode = mode,
                                availWidthDp = innerAvail,
                                surfaceBgHex = surfaceBgHex,
                                inheritedFg = quoteInk,
                                cardDepth = cardDepth,
                                fillWidth = true,
                                compactParagraph = false,
                                interactive = interactive,
                                store = store,
                            )
                        }
                    }
                }
            }
        }
        is DocBlockDto.ListBlock -> {
            val innerAvail = (availWidthDp - 28f).coerceAtLeast(100f)
            val markerInk = surfaceMutedInk(surfaceBgHex)
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                block.items.forEachIndexed { idx, itemBlocks ->
                    val visibleItemBlocks = itemBlocks.filterNot { it.isVisiblyEmpty() }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.Top,
                    ) {
                        Text(
                            text = if (block.ordered) "${idx + 1}." else "•",
                            fontSize = 13.5.sp,
                            color = markerInk,
                            modifier = Modifier.width(20.dp),
                        )
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(5.dp),
                        ) {
                            visibleItemBlocks.forEachIndexed { bi, inner ->
                                RenderDocBlock(
                                    panelId = panelId,
                                    blockId = "$blockId-li$idx-$bi",
                                    block = inner,
                                    mode = mode,
                                    availWidthDp = innerAvail,
                                    surfaceBgHex = surfaceBgHex,
                                    inheritedFg = inheritedFg,
                                    cardDepth = cardDepth,
                                    fillWidth = true,
                                    compactParagraph = false,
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
            RenderCodeBlock(
                blockId = blockId,
                text = block.text,
                surfaceBgHex = surfaceBgHex,
                interactive = interactive,
                store = store,
            )
        }
        is DocBlockDto.Rule -> {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(vertical = 3.dp)
                    .height(1.dp)
                    .background(surfaceSubtleBorder(surfaceBgHex)),
            )
        }
        is DocBlockDto.Image -> {
            RenderImageBlock(
                panelId = panelId,
                block = block,
                availWidthDp = availWidthDp,
                surfaceBgHex = surfaceBgHex,
                fillWidth = fillWidth,
                interactive = interactive,
                store = store,
            )
        }
        is DocBlockDto.Table -> {
            RenderTableBlock(
                panelId = panelId,
                block = block,
                availWidthDp = availWidthDp,
                surfaceBgHex = surfaceBgHex,
                defaultInk = defaultInk,
                interactive = interactive,
                store = store,
            )
        }
        is DocBlockDto.Card -> {
            RenderCardBlock(
                panelId = panelId,
                blockId = blockId,
                block = block,
                mode = mode,
                availWidthDp = availWidthDp,
                surfaceBgHex = surfaceBgHex,
                inheritedFg = inheritedFg,
                cardDepth = cardDepth,
                interactive = interactive,
                store = store,
            )
        }
        is DocBlockDto.Columns -> {
            RenderColumnsBlock(
                panelId = panelId,
                blockId = blockId,
                block = block,
                mode = mode,
                availWidthDp = availWidthDp,
                surfaceBgHex = surfaceBgHex,
                inheritedFg = inheritedFg,
                cardDepth = cardDepth,
                interactive = interactive,
                store = store,
            )
        }
        is DocBlockDto.ButtonLink -> {
            val hasFill = block.bg != null
            val fillHex = block.bg ?: 0xFFFFFFL
            val fill = if (hasFill) rgbColor(block.bg) ?: SuperappColors.Ink else SuperappColors.Surface
            val textCol = if (hasFill) {
                Color(0xFF000000L or ensureContrastHex(fillHex, block.fg))
            } else {
                SuperappColors.Ink
            }
            val isLightFill = block.bg?.let { c ->
                val r = ((c shr 16) and 0xFF).toFloat()
                val g = ((c shr 8) and 0xFF).toFloat()
                val b = (c and 0xFF).toFloat()
                (0.299f * r + 0.587f * g + 0.114f * b) > 224f
            } == true
            val lowSurfaceContrast = hasFill && wcagContrast(fillHex, surfaceBgHex) < 1.35
            val borderCol = when {
                !hasFill -> SuperappColors.BorderFocused
                isLightFill -> SuperappColors.Border
                lowSurfaceContrast -> if (isDarkSurface(surfaceBgHex)) Color(0xFF4A4A4A) else SuperappColors.Border
                else -> null
            }
            val shape = RoundedCornerShape(if (block.fullWidth) 12.dp else 20.dp)
            DisableSelection {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(vertical = 3.dp),
                    horizontalAlignment = horizontalAlignFor(block.align),
                ) {
                    Box(
                        modifier = Modifier
                            .then(if (block.fullWidth) Modifier.fillMaxWidth() else Modifier)
                            .clip(shape)
                            .background(fill)
                            .then(if (borderCol != null) Modifier.border(1.dp, borderCol, shape) else Modifier)
                            .then(
                                if (interactive) {
                                    Modifier.clickable { store.openExternalUrl(block.href, panelId = panelId) }
                                } else {
                                    Modifier
                                },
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
                            textAlign = TextAlign.Center,
                        )
                    }
                }
            }
        }
        is DocBlockDto.Media -> {
            RenderMediaBlock(
                panelId = panelId,
                block = block,
                interactive = interactive,
                store = store,
            )
        }
        is DocBlockDto.BarChart -> {
            RenderBarChartBlock(
                block = block,
                surfaceBgHex = surfaceBgHex,
            )
        }
        is DocBlockDto.SegmentedBar -> {
            RenderSegmentedBarBlock(block = block)
        }
    }
}

@Composable
private fun RenderBarChartBlock(
    block: DocBlockDto.BarChart,
    surfaceBgHex: Long,
) {
    if (block.bars.isEmpty()) return
    val chartH = block.maxHeightPx.toFloat().coerceIn(48f, 112f)
    val maxBarVal = block.bars.maxOfOrNull { col -> col.segments.sumOf { it.value }.toFloat() } ?: 0f
    val scaleMax = maxOf(block.maxHeightPx.toFloat(), maxBarVal, 1f)
    val barGap = when {
        block.bars.size > 14 -> 2.dp
        block.bars.size > 8 -> 4.dp
        else -> 6.dp
    }
    val axisColor = surfaceSubtleBorder(surfaceBgHex)
    val labelInk = surfaceMutedInk(surfaceBgHex)
    val hasLabels = block.bars.any { it.label.isNotEmpty() }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 4.dp),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(chartH.dp),
            horizontalArrangement = Arrangement.spacedBy(barGap),
            verticalAlignment = Alignment.Bottom,
        ) {
            for (col in block.bars) {
                val active = col.segments.filter { it.value > 0 }
                Column(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxHeight(),
                    verticalArrangement = Arrangement.Bottom,
                ) {
                    active.forEachIndexed { si, seg ->
                        val segH = ((seg.value.toFloat() / scaleMax) * chartH).coerceIn(2f, chartH)
                        val shape = if (si == 0) RoundedCornerShape(topStart = 1.5.dp, topEnd = 1.5.dp) else RoundedCornerShape(0.dp)
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(segH.dp)
                                .clip(shape)
                                .background(Color(0xFF000000L or (seg.color and 0xFFFFFFL))),
                        )
                    }
                }
            }
        }
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(axisColor),
        )
        if (hasLabels) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(barGap),
            ) {
                for (col in block.bars) {
                    Text(
                        text = col.label,
                        fontSize = 10.sp,
                        color = labelInk,
                        textAlign = TextAlign.Center,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                }
            }
        }
    }
}

@Composable
private fun RenderSegmentedBarBlock(block: DocBlockDto.SegmentedBar) {
    val active = block.segments.filter { it.value > 0 }
    if (active.isEmpty()) return
    val barH = block.heightPx.coerceIn(6, 20).dp
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(barH)
            .clip(RoundedCornerShape(3.dp)),
    ) {
        for (seg in active) {
            Box(
                modifier = Modifier
                    .weight(seg.value.toFloat())
                    .fillMaxHeight()
                    .background(Color(0xFF000000L or (seg.color and 0xFFFFFFL))),
            )
        }
    }
}

internal data class CodeCopyButtonPalette(
    val bgHex: Long,
    val borderHex: Long,
    val inkHex: Long,
)

internal fun codeCopyButtonPalette(surfaceBgHex: Long, copied: Boolean): CodeCopyButtonPalette =
    if (isDarkSurface(surfaceBgHex)) {
        if (copied) {
            CodeCopyButtonPalette(bgHex = 0xF0F0F0L, borderHex = 0xF0F0F0L, inkHex = 0x111111L)
        } else {
            CodeCopyButtonPalette(bgHex = 0x2C2C2CL, borderHex = 0x474747L, inkHex = 0xE0E0E0L)
        }
    } else if (copied) {
        CodeCopyButtonPalette(bgHex = 0x111111L, borderHex = 0x111111L, inkHex = 0xFFFFFFL)
    } else {
        CodeCopyButtonPalette(bgHex = 0xFFFFFFL, borderHex = 0xE0E0E0L, inkHex = 0x525252L)
    }

@Composable
private fun RenderCodeBlock(
    blockId: String,
    text: String,
    surfaceBgHex: Long,
    interactive: Boolean,
    store: CoreStore,
) {
    val dark = isDarkSurface(surfaceBgHex)
    val codeBg = if (dark) Color(0xFF1F1F1F) else SuperappColors.InsetBg
    val codeInk = if (dark) Color(0xFFF0F0F0) else SuperappColors.Ink
    val copied = store.copiedCodeBlock.value?.matches(blockId, text) == true
    val palette = codeCopyButtonPalette(surfaceBgHex, copied)
    val btnBg = Color(0xFF000000L or palette.bgHex)
    val btnBorder = Color(0xFF000000L or palette.borderHex)
    val btnInk = Color(0xFF000000L or palette.inkHex)

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(8.dp))
            .background(codeBg)
            .border(1.dp, surfaceSubtleBorder(surfaceBgHex), RoundedCornerShape(8.dp)),
    ) {
        DisableSelection {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 11.dp, end = 7.dp, top = 6.dp),
                horizontalArrangement = Arrangement.End,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(
                    modifier = Modifier
                        .clip(RoundedCornerShape(5.dp))
                        .background(btnBg)
                        .border(1.dp, btnBorder, RoundedCornerShape(5.dp))
                        .then(
                            if (interactive) {
                                Modifier.clickable(role = Role.Button) {
                                    store.copyCodeBlock(blockId, text)
                                }
                            } else {
                                Modifier
                            },
                        )
                        .padding(horizontal = 10.dp, vertical = 5.dp),
                ) {
                    Text(
                        text = if (copied) "✓ Copied" else "Copy",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                        color = btnInk,
                    )
                }
            }
        }
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .then(
                    if (interactive) {
                        Modifier.horizontalScroll(rememberScrollState())
                    } else {
                        Modifier.clipToBounds()
                    },
                )
                .padding(start = 11.dp, end = 11.dp, top = 4.dp, bottom = 11.dp),
        ) {
            Text(
                text = text,
                fontFamily = SuperappColors.Mono,
                fontSize = 12.sp,
                lineHeight = 18.sp,
                color = codeInk,
                softWrap = false,
                overflow = TextOverflow.Clip,
            )
        }
    }
}

@Composable
private fun RenderMediaBlock(
    panelId: Long,
    block: DocBlockDto.Media,
    interactive: Boolean,
    store: CoreStore,
) {
    val key = remember(panelId, block.mediaId) { MediaKey(panelId, block.mediaId) }
    val isVideo = block.kind == "video"
    val coordinator = store.mediaCoordinator
    val clipState by coordinator.observe(key, defaultMuted = block.muted)
    val req = remember(panelId, block) {
        MediaClipRequest(
            key = key,
            isVideo = isVideo,
            srcUrl = block.srcUrl,
            muted = block.muted,
            looping = block.looping,
            autoplay = block.autoplay,
        )
    }
    var activeSurface by remember(key) { mutableStateOf<android.view.Surface?>(null) }

    DisposableEffect(key) {
        onDispose {
            coordinator.setClipVisibility(req, visible = false)
        }
    }

    val visibilityModifier = Modifier.onGloballyPositioned { coords ->
        if (!interactive) {
            coordinator.setClipVisibility(req, visible = false)
            return@onGloballyPositioned
        }
        val sizeH = coords.size.height.toFloat()
        val sizeW = coords.size.width.toFloat()
        if (sizeH <= 1f || sizeW <= 1f) {
            coordinator.setClipVisibility(req, visible = false)
            return@onGloballyPositioned
        }
        val clipped = coords.boundsInWindow()
        val isHalfVisible = (clipped.height / sizeH) >= 0.5f && (clipped.width / sizeW) >= 0.5f
        coordinator.setClipVisibility(req, visible = isHalfVisible, surface = activeSurface)
    }

    val shape = RoundedCornerShape(6.dp)
    if (clipState.status == MediaPlaybackStatus.Failed) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(shape)
                .background(SuperappColors.InsetBg)
                .border(1.dp, SuperappColors.Border, shape)
                .padding(horizontal = 12.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                text = "Media unavailable · ${clipState.error ?: "error"}",
                fontSize = 12.sp,
                color = SuperappColors.InkSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            val pillShape = RoundedCornerShape(4.dp)
            Box(
                modifier = Modifier
                    .clip(pillShape)
                    .background(SuperappColors.Surface)
                    .border(1.dp, SuperappColors.Border, pillShape)
                    .then(
                        if (interactive) {
                            Modifier.clickable {
                                coordinator.togglePlay(
                                    req,
                                    interactive = !coordinator.isMuted(key, req.muted),
                                    surface = activeSurface,
                                )
                            }
                        } else {
                            Modifier
                        },
                    )
                    .padding(horizontal = 8.dp, vertical = 4.dp),
            ) {
                Text(text = "Retry", fontSize = 11.5.sp, color = SuperappColors.Ink)
            }
            Box(
                modifier = Modifier
                    .clip(pillShape)
                    .background(SuperappColors.Surface)
                    .border(1.dp, SuperappColors.BorderFocused, pillShape)
                    .then(
                        if (interactive) {
                            Modifier.clickable { store.openExternalUrl(block.srcUrl, panelId = panelId) }
                        } else {
                            Modifier
                        },
                    )
                    .padding(horizontal = 8.dp, vertical = 4.dp),
            ) {
                Text(
                    text = block.fallbackLabel.ifBlank { if (isVideo) "Open video ↗" else "Open audio ↗" },
                    fontSize = 11.5.sp,
                    color = SuperappColors.Ink,
                )
            }
        }
        return
    }

    val isPlaying = clipState.status == MediaPlaybackStatus.Playing
    val isLoading = clipState.status == MediaPlaybackStatus.Loading
    val playGlyph = when {
        isLoading -> "…"
        isPlaying -> "❚❚"
        else -> "▶"
    }
    val progress = clipState.durationMs?.takeIf { it > 0L }?.let { dur ->
        (clipState.positionMs.toFloat() / dur.toFloat()).coerceIn(0f, 1f)
    } ?: 0f
    val timeText = when {
        clipState.durationMs != null && clipState.durationMs!! > 0L ->
            "${formatMediaTimeMs(clipState.positionMs)} / ${formatMediaTimeMs(clipState.durationMs!!)}"
        isLoading -> "Loading…"
        clipState.positionMs > 0L -> formatMediaTimeMs(clipState.positionMs)
        isVideo -> "Video"
        else -> "Audio"
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .then(visibilityModifier)
            .clip(shape)
            .background(SuperappColors.InsetBg)
            .border(1.dp, SuperappColors.Border, shape),
    ) {
        if (isVideo) {
            val aspect = if (block.width != null && block.height != null && block.width > 0 && block.height > 0) {
                (block.width.toFloat() / block.height.toFloat()).coerceIn(0.5f, 2.5f)
            } else {
                16f / 9f
            }
            val posterBmp = (rememberLocalImageState(block.posterLocalPath) as? DecodedImageState.Ready)?.bitmap
            val surfaceActive = clipState.status == MediaPlaybackStatus.Playing ||
                clipState.status == MediaPlaybackStatus.Loading

            BoxWithConstraints(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(SuperappColors.InsetBg),
            ) {
                val targetHeightDp = (maxWidth.value / aspect).coerceIn(140f, 280f).dp
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(targetHeightDp)
                        .then(
                            if (interactive) {
                                Modifier.clickable {
                                    coordinator.togglePlay(
                                        req,
                                        interactive = !coordinator.isMuted(key, req.muted),
                                        surface = activeSurface,
                                    )
                                }
                            } else {
                                Modifier
                            },
                        ),
                    contentAlignment = Alignment.Center,
                ) {
                    if (surfaceActive) {
                        AndroidEmbeddedExternalSurface(
                            modifier = Modifier.fillMaxSize(),
                        ) {
                            onSurface { surface, _, _ ->
                                activeSurface = surface
                                coordinator.attachSurface(key, surface)
                                surface.onDestroyed {
                                    coordinator.detachSurface(key, surface)
                                    if (activeSurface === surface) {
                                        activeSurface = null
                                    }
                                }
                            }
                        }
                    }
                    if (!clipState.hasPreparedPlayer && posterBmp != null) {
                        Image(
                            bitmap = posterBmp,
                            contentDescription = "Video poster",
                            contentScale = ContentScale.Fit,
                            modifier = Modifier.fillMaxSize(),
                        )
                    }

                    if (!isPlaying) {
                        val badgeShape = RoundedCornerShape(999.dp)
                        Box(
                            modifier = Modifier
                                .clip(badgeShape)
                                .background(SuperappColors.Surface)
                                .border(1.dp, SuperappColors.BorderFocused, badgeShape)
                                .padding(horizontal = 14.dp, vertical = 7.dp),
                        ) {
                            Text(
                                text = if (isLoading) "Loading…" else "▶ Play",
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                                color = SuperappColors.Ink,
                            )
                        }
                    }
                }
            }

            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(1.dp)
                    .background(SuperappColors.Border),
            )
        }

        // Monochrome transport strip (shared by Video and Audio)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(36.dp)
                .padding(horizontal = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            val btnShape = RoundedCornerShape(4.dp)
            Box(
                modifier = Modifier
                    .size(width = 28.dp, height = 24.dp)
                    .clip(btnShape)
                    .background(SuperappColors.Surface)
                    .border(1.dp, SuperappColors.Border, btnShape)
                    .then(
                        if (interactive) {
                            Modifier.clickable {
                                coordinator.togglePlay(
                                    req,
                                    interactive = !coordinator.isMuted(key, req.muted),
                                    surface = activeSurface,
                                )
                            }
                        } else {
                            Modifier
                        },
                    ),
                contentAlignment = Alignment.Center,
            ) {
                Text(text = playGlyph, fontSize = 11.sp, color = SuperappColors.Ink)
            }

            Box(
                modifier = Modifier
                    .weight(1f)
                    .height(22.dp)
                    .then(
                        if (interactive && clipState.durationMs != null && clipState.durationMs!! > 0L) {
                            Modifier.pointerInput(key) {
                                detectTapGestures { offset ->
                                    if (size.width > 0) {
                                        val frac = (offset.x / size.width.toFloat()).coerceIn(0f, 1f)
                                        coordinator.seekFraction(key, frac)
                                    }
                                }
                            }
                        } else {
                            Modifier
                        },
                    ),
                contentAlignment = Alignment.CenterStart,
            ) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(2.dp)
                        .background(SuperappColors.Border),
                ) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth(progress)
                            .fillMaxHeight()
                            .background(SuperappColors.Ink),
                    )
                }
            }

            Text(
                text = timeText,
                fontSize = 10.5.sp,
                fontFamily = SuperappColors.Mono,
                color = SuperappColors.InkSecondary,
                maxLines = 1,
            )

            Text(
                text = if (clipState.muted) "muted" else "audio",
                fontSize = 10.5.sp,
                color = if (clipState.muted) SuperappColors.InkMuted else SuperappColors.InkSecondary,
                modifier = Modifier
                    .then(
                        if (interactive) {
                            Modifier.clickable { coordinator.toggleMute(key, defaultMuted = block.muted) }
                        } else {
                            Modifier
                        },
                    )
                    .padding(horizontal = 4.dp, vertical = 2.dp),
            )

            Text(
                text = "↗",
                fontSize = 12.sp,
                color = SuperappColors.InkSecondary,
                modifier = Modifier
                    .then(
                        if (interactive) {
                            Modifier.clickable { store.openExternalUrl(block.srcUrl, panelId = panelId) }
                        } else {
                            Modifier
                        },
                    )
                    .padding(horizontal = 4.dp, vertical = 2.dp),
            )
        }
    }
}

// =============================================================================
// Block Sub-Renderers: Image, Table, Card, Columns
// =============================================================================

@Composable
private fun RenderImageBlock(
    panelId: Long,
    block: DocBlockDto.Image,
    availWidthDp: Float,
    surfaceBgHex: Long,
    fillWidth: Boolean,
    interactive: Boolean,
    store: CoreStore,
) {
    val imageState = rememberLocalImageState(block.localPath)
    val effectiveFailed = block.failed || (!block.localPath.isNullOrBlank() && imageState is DecodedImageState.Failed)
    val cleanAlt = remember(block.alt) { sanitizeImageAlt(block.alt) }
    val placeholderBg = if (isDarkSurface(surfaceBgHex)) Color(0xFF262626) else SuperappColors.InsetBg
    val placeholderBorder = surfaceSubtleBorder(surfaceBgHex)
    val placeholderInk = surfaceMutedInk(surfaceBgHex)
    val clickMod = if (interactive && !block.link.isNullOrBlank()) {
        Modifier.clickable { store.openExternalUrl(block.link, panelId = panelId) }
    } else {
        Modifier
    }

    val isCompactIcon = block.isAvatar ||
        (block.width != null && block.width <= 56 && (block.height == null || block.height <= 56)) ||
        availWidthDp <= 64f

    if (effectiveFailed && cleanAlt.isBlank()) {
        return
    }

    val renderInner: @Composable () -> Unit = {
        when {
            imageState is DecodedImageState.Ready -> {
                val bmp = imageState.bitmap
                val tinyUiIcon = (block.width ?: 999) <= 24 && (block.height ?: 999) <= 24
                val shape = RoundedCornerShape(
                    when {
                        tinyUiIcon -> 0.dp
                        block.isAvatar -> 10.dp
                        else -> 6.dp
                    },
                )
                val display = computeImageDisplaySize(
                    intrinsicWidthPx = bmp.width,
                    intrinsicHeightPx = bmp.height,
                    attrWidth = block.width,
                    attrHeight = block.height,
                    maxWidthDp = availWidthDp,
                    maxHeightDp = 420f,
                    isAvatar = block.isAvatar,
                )
                Image(
                    bitmap = bmp,
                    contentDescription = cleanAlt.ifBlank { "Image" },
                    contentScale = ContentScale.Fit,
                    modifier = Modifier
                        .width(display.widthDp.dp)
                        .height(display.heightDp.dp)
                        .clip(shape)
                        .then(clickMod),
                )
            }
            effectiveFailed -> {
                if (cleanAlt.isBlank()) {
                    // Hidden failed icon/decorative image.
                } else if (isCompactIcon) {
                    val side = (block.width ?: block.height)?.toFloat()?.coerceIn(18f, 44f)
                        ?.coerceAtMost(availWidthDp) ?: minOf(28f, availWidthDp)
                    val shape = RoundedCornerShape(if (block.isAvatar) 8.dp else 6.dp)
                    Box(
                        modifier = Modifier
                            .size(side.dp)
                            .clip(shape)
                            .background(placeholderBg)
                            .border(1.dp, placeholderBorder, shape)
                            .then(clickMod),
                    )
                } else {
                    val shape = RoundedCornerShape(7.dp)
                    Box(
                        modifier = Modifier
                            .widthIn(max = availWidthDp.dp)
                            .clip(shape)
                            .background(placeholderBg)
                            .border(1.dp, placeholderBorder, shape)
                            .then(clickMod)
                            .padding(horizontal = 9.dp, vertical = 5.dp),
                    ) {
                        Text(
                            text = cleanAlt,
                            fontSize = 11.sp,
                            color = placeholderInk,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
            else -> {
                // Loading state: quiet compact box for icons/avatars, exact-ratio box for sized
                // banners (no layout jump when the bitmap arrives), compact pill when unsized.
                if (isCompactIcon) {
                    val side = (block.width ?: block.height)?.toFloat()?.coerceIn(18f, 48f)
                        ?.coerceAtMost(availWidthDp) ?: minOf(32f, availWidthDp)
                    val shape = RoundedCornerShape(if (block.isAvatar) 9.dp else 6.dp)
                    Box(
                        modifier = Modifier
                            .size(side.dp)
                            .clip(shape)
                            .background(placeholderBg)
                            .border(1.dp, placeholderBorder, shape)
                            .then(clickMod),
                    )
                } else if (block.width != null && block.height != null && block.width > 0 && block.height > 0) {
                    val display = computeImageDisplaySize(
                        intrinsicWidthPx = 0,
                        intrinsicHeightPx = 0,
                        attrWidth = block.width,
                        attrHeight = block.height,
                        maxWidthDp = availWidthDp,
                        maxHeightDp = 240f,
                        isAvatar = block.isAvatar,
                    )
                    val shape = RoundedCornerShape(8.dp)
                    Box(
                        modifier = Modifier
                            .width(display.widthDp.dp)
                            .height(display.heightDp.dp)
                            .clip(shape)
                            .background(placeholderBg)
                            .border(1.dp, placeholderBorder, shape)
                            .then(clickMod)
                            .padding(horizontal = 8.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        if (display.widthDp >= 110f && display.heightDp >= 36f && cleanAlt.isNotBlank()) {
                            Text(
                                text = cleanAlt,
                                fontSize = 11.sp,
                                color = placeholderInk,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                textAlign = TextAlign.Center,
                            )
                        }
                    }
                } else {
                    val shape = RoundedCornerShape(7.dp)
                    Box(
                        modifier = Modifier
                            .widthIn(max = availWidthDp.dp)
                            .clip(shape)
                            .background(placeholderBg)
                            .border(1.dp, placeholderBorder, shape)
                            .then(clickMod)
                            .padding(horizontal = 10.dp, vertical = 7.dp),
                    ) {
                        Text(
                            text = if (cleanAlt.isBlank()) "Loading image…" else "$cleanAlt · loading…",
                            fontSize = 11.sp,
                            color = placeholderInk,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }
    }

    if (fillWidth) {
        Column(
            modifier = Modifier.fillMaxWidth(),
            horizontalAlignment = horizontalAlignFor(block.align),
        ) {
            renderInner()
        }
    } else {
        Box(contentAlignment = Alignment.Center) {
            renderInner()
        }
    }
}

@Composable
private fun RenderTableBlock(
    panelId: Long,
    block: DocBlockDto.Table,
    availWidthDp: Float,
    surfaceBgHex: Long,
    defaultInk: Color,
    interactive: Boolean,
    store: CoreStore,
) {
    val layout = remember(block.headers, block.rows, availWidthDp) {
        computeTableColumnWidthsDp(block.headers, block.rows, availWidthDp)
    }
    if (layout.colCount == 0) return

    val dark = isDarkSurface(surfaceBgHex)
    val borderCol = surfaceSubtleBorder(surfaceBgHex)
    val headerBgHex = if (dark) 0x242424L else 0xF5F5F5L
    val headerBg = Color(0xFF000000L or headerBgHex)
    val headerInk = Color(0xFF000000L or ensureContrastHex(headerBgHex, null))
    val shape = RoundedCornerShape(8.dp)

    val tableBody: @Composable () -> Unit = {
        Column(
            modifier = if (layout.needsHorizontalScroll) Modifier else Modifier.fillMaxWidth(),
        ) {
            if (block.headers.isNotEmpty()) {
                Row(
                    modifier = Modifier
                        .then(if (layout.needsHorizontalScroll) Modifier else Modifier.fillMaxWidth())
                        .background(headerBg),
                    verticalAlignment = Alignment.Top,
                ) {
                    for (ci in 0 until layout.colCount) {
                        val cell = block.headers.getOrNull(ci).orEmpty()
                        val colAlign = block.colAligns.getOrNull(ci) ?: "left"
                        val cellMod = if (layout.needsHorizontalScroll) {
                            Modifier.width(layout.colWidthsDp[ci].dp)
                        } else {
                            Modifier.weight(layout.colWidthsDp[ci].coerceAtLeast(1f))
                        }
                        Box(modifier = cellMod.padding(horizontal = 6.dp, vertical = 6.dp)) {
                            RenderInlineSpans(
                                panelId = panelId,
                                spans = cell,
                                fontSize = 11.5.sp,
                                lineHeight = 15.5.sp,
                                baseWeight = FontWeight.SemiBold,
                                surfaceBgHex = headerBgHex,
                                baseColor = headerInk,
                                align = colAlign,
                                fillWidth = true,
                                interactive = interactive,
                                store = store,
                            )
                        }
                    }
                }
            }
            block.rows.forEachIndexed { ri, row ->
                if (ri > 0 || block.headers.isNotEmpty()) {
                    val dividerWidth = if (layout.needsHorizontalScroll) {
                        Modifier.width(layout.colWidthsDp.sum().dp)
                    } else {
                        Modifier.fillMaxWidth()
                    }
                    Box(
                        modifier = dividerWidth
                            .height(1.dp)
                            .background(borderCol),
                    )
                }
                Row(
                    modifier = if (layout.needsHorizontalScroll) Modifier else Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    for (ci in 0 until layout.colCount) {
                        val cell = row.getOrNull(ci).orEmpty()
                        val colAlign = block.colAligns.getOrNull(ci) ?: "left"
                        val isOnlySwatch = cell.size == 1 && cell[0] is InlineSpanDto.Swatch
                        val cellMod = if (layout.needsHorizontalScroll) {
                            Modifier.width(layout.colWidthsDp[ci].dp)
                        } else {
                            Modifier.weight(layout.colWidthsDp[ci].coerceAtLeast(1f))
                        }
                        Box(
                            modifier = cellMod.padding(
                                horizontal = if (isOnlySwatch) 4.dp else 6.dp,
                                vertical = 6.dp,
                            ),
                            contentAlignment = if (isOnlySwatch) Alignment.Center else Alignment.CenterStart,
                        ) {
                            if (isOnlySwatch) {
                                val sw = cell[0] as InlineSpanDto.Swatch
                                Box(
                                    modifier = Modifier
                                        .size(10.dp)
                                        .clip(RoundedCornerShape(2.5.dp))
                                        .background(Color(0xFF000000L or (sw.color and 0xFFFFFFL)))
                                        .border(0.5.dp, Color(0x22000000), RoundedCornerShape(2.5.dp)),
                                )
                            } else {
                                RenderInlineSpans(
                                    panelId = panelId,
                                    spans = cell,
                                    fontSize = 12.5.sp,
                                    lineHeight = 17.sp,
                                    baseWeight = FontWeight.Normal,
                                    surfaceBgHex = surfaceBgHex,
                                    baseColor = defaultInk,
                                    align = colAlign,
                                    fillWidth = true,
                                    interactive = interactive,
                                    store = store,
                                )
                            }
                        }
                    }
                }
            }
        }
    }

    Box(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .border(1.dp, borderCol, shape)
            .then(if (layout.needsHorizontalScroll) Modifier.horizontalScroll(rememberScrollState()) else Modifier),
    ) {
        tableBody()
    }
}

@Composable
private fun RenderCardBlock(
    panelId: Long,
    blockId: String,
    block: DocBlockDto.Card,
    mode: String,
    availWidthDp: Float,
    surfaceBgHex: Long,
    inheritedFg: Color?,
    cardDepth: Int,
    interactive: Boolean,
    store: CoreStore,
) {
    val effectiveBg = block.bg ?: surfaceBgHex
    val cardFg = if (block.bg != null || block.fg != null) {
        Color(0xFF000000L or ensureContrastHex(effectiveBg, block.fg))
    } else {
        inheritedFg
    }
    val bgColor = rgbColor(block.bg)
    val borderColor = rgbColor(block.border)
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
                        blockId = "$blockId-b0",
                        block = inner,
                        mode = mode,
                        availWidthDp = side.toFloat(),
                        surfaceBgHex = effectiveBg,
                        inheritedFg = cardFg,
                        cardDepth = cardDepth + 1,
                        fillWidth = false,
                        compactParagraph = true,
                        interactive = interactive,
                        store = store,
                    )
                }
            }
        }
        return
    }

    val visibleChildren = remember(block.blocks) { block.blocks.filterNot { it.isVisiblyEmpty() } }
    if (visibleChildren.isEmpty()) return

    val hasVisibleChrome = block.border != null || (block.bg != null && block.bg != surfaceBgHex)
    val padDp = if (!hasVisibleChrome) {
        0f
    } else if (availWidthDp < 360f || cardDepth >= 1) {
        block.paddingPx.coerceIn(8, 14).toFloat()
    } else {
        block.paddingPx.coerceIn(10, 18).toFloat()
    }
    val rad = if (hasVisibleChrome) block.radiusPx.coerceIn(0, 22).dp else 0.dp
    val shape = RoundedCornerShape(rad)
    val cardAvail = mw?.toFloat()?.let { minOf(it, availWidthDp) } ?: availWidthDp
    val innerAvail = (cardAvail - padDp * 2f).coerceAtLeast(80f)

    Column(
        modifier = Modifier.fillMaxWidth(),
        horizontalAlignment = horizontalAlignFor(block.align),
    ) {
        Column(
            modifier = Modifier
                .then(if (mw != null) Modifier.widthIn(max = mw.dp) else Modifier)
                .fillMaxWidth()
                .then(if (hasVisibleChrome) Modifier.clip(shape) else Modifier)
                .then(if (hasVisibleChrome && bgColor != null) Modifier.background(bgColor) else Modifier)
                .then(if (borderColor != null) Modifier.border(1.dp, borderColor, shape) else Modifier)
                .then(if (padDp > 0f) Modifier.padding(padDp.dp) else Modifier),
            horizontalAlignment = horizontalAlignFor(block.align),
            verticalArrangement = Arrangement.spacedBy(if (cardDepth >= 1) 8.dp else 10.dp),
        ) {
            visibleChildren.forEachIndexed { ci, inner ->
                RenderDocBlock(
                    panelId = panelId,
                    blockId = "$blockId-c$ci",
                    block = inner,
                    mode = mode,
                    availWidthDp = innerAvail,
                    surfaceBgHex = effectiveBg,
                    inheritedFg = cardFg,
                    cardDepth = cardDepth + 1,
                    fillWidth = true,
                    compactParagraph = false,
                    interactive = interactive,
                    store = store,
                )
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun RenderColumnsBlock(
    panelId: Long,
    blockId: String,
    block: DocBlockDto.Columns,
    mode: String,
    availWidthDp: Float,
    surfaceBgHex: Long,
    inheritedFg: Color?,
    cardDepth: Int,
    interactive: Boolean,
    store: CoreStore,
) {
    val cols = remember(block.cols) {
        block.cols.map { col -> col.filterNot { it.isVisiblyEmpty() } }.filter { it.isNotEmpty() }
    }
    if (cols.isEmpty()) return
    val colKinds = remember(cols, availWidthDp) { classifyRichColumns(cols, availWidthDp) }
    val isStepBar = cols.size >= 2 && colKinds.all { it is RichColKind.StepBadge }
    val allIconsOrThumbs = cols.size >= 2 &&
        colKinds.all { it is RichColKind.Icon || it is RichColKind.Thumbnail }

    if (allIconsOrThumbs) {
        FlowRow(
            modifier = Modifier
                .fillMaxWidth()
                .padding(vertical = 4.dp),
            horizontalArrangement = Arrangement.spacedBy(12.dp, Alignment.CenterHorizontally),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            cols.forEachIndexed { ci, colBlocks ->
                val cw = when (val k = colKinds[ci]) {
                    is RichColKind.Icon -> k.sizeDp
                    is RichColKind.Thumbnail -> effectiveThumbWidthDp(k.widthDp, availWidthDp)
                    else -> 40f
                }
                Box(
                    modifier = Modifier.width(cw.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    colBlocks.forEachIndexed { bi, inner ->
                        RenderDocBlock(
                            panelId = panelId,
                            blockId = "$blockId-col$ci-$bi",
                            block = inner,
                            mode = mode,
                            availWidthDp = cw,
                            surfaceBgHex = surfaceBgHex,
                            inheritedFg = inheritedFg,
                            cardDepth = cardDepth,
                            fillWidth = false,
                            compactParagraph = false,
                            interactive = interactive,
                            store = store,
                        )
                    }
                }
            }
        }
        return
    }

    val hasFlexible = colKinds.any { it is RichColKind.Flexible || it is RichColKind.StepBadge }
    val isTransactionRow = cols.size == 3 &&
        colKinds[0] is RichColKind.Icon &&
        colKinds[2] is RichColKind.CompactRight
    val isListItemRow = cols.size == 3 &&
        colKinds[0] is RichColKind.CompactLead &&
        colKinds[1] is RichColKind.Flexible &&
        colKinds[2] is RichColKind.CompactRight
    val isHeadingLegendRow = cols.size == 2 &&
        colKinds[0] is RichColKind.CompactLead &&
        (colKinds[0] as RichColKind.CompactLead).widthDp >= 80f &&
        colKinds[1] is RichColKind.Flexible
    val isKvRow = cols.size == 2 &&
        colKinds[0] is RichColKind.Flexible &&
        colKinds[1] is RichColKind.CompactRight
    val isMediaRow = !isStepBar && !isListItemRow && !isHeadingLegendRow && colKinds.any {
        it is RichColKind.Icon || it is RichColKind.Thumbnail || it is RichColKind.CompactRight
    }
    val compactMaxWidths = cols.mapIndexed { ci, col ->
        if (colKinds[ci] is RichColKind.CompactRight && hasFlexible) {
            computeCompactRightMaxWidthDp(col, availWidthDp)
        } else {
            0f
        }
    }
    val stack = shouldStackColumns(colKinds, availWidthDp, compactMaxWidths)

    if (stack) {
        Column(
            modifier = Modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            cols.forEachIndexed { ci, col ->
                val visible = col.filterNot { it.isVisiblyEmpty() }
                if (visible.isEmpty()) return@forEachIndexed
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(7.dp),
                ) {
                    visible.forEachIndexed { bi, inner ->
                        RenderDocBlock(
                            panelId = panelId,
                            blockId = "$blockId-col$ci-$bi",
                            block = inner,
                            mode = mode,
                            availWidthDp = availWidthDp,
                            surfaceBgHex = surfaceBgHex,
                            inheritedFg = inheritedFg,
                            cardDepth = cardDepth,
                            fillWidth = true,
                            compactParagraph = false,
                            interactive = interactive,
                            store = store,
                        )
                    }
                }
            }
        }
        return
    }

    val gapDp = when {
        isStepBar -> 6f
        isTransactionRow || isListItemRow || isKvRow -> 10f
        else -> 12f
    }
    val hasCompactRight = colKinds.any { it is RichColKind.CompactRight }
    val fixedUsed = colKinds.mapIndexed { ci, kind ->
        when (kind) {
            is RichColKind.Icon -> kind.sizeDp
            is RichColKind.Thumbnail -> effectiveThumbWidthDp(kind.widthDp, availWidthDp, hasCompactRight)
            is RichColKind.CompactLead -> kind.widthDp
            is RichColKind.CompactRight -> if (hasFlexible) compactMaxWidths[ci] else 0f
            else -> 0f
        }
    }.sum()
    val flexCount = colKinds.count {
        it is RichColKind.Flexible || it is RichColKind.StepBadge ||
            (!hasFlexible && it is RichColKind.CompactRight)
    }.coerceAtLeast(1)
    val totalGaps = gapDp * (cols.size - 1).coerceAtLeast(0)
    val flexColW = ((availWidthDp - fixedUsed - totalGaps) / flexCount.toFloat()).coerceAtLeast(80f)

    val rowVerticalAlign = when {
        isStepBar || isListItemRow -> Alignment.Top
        isHeadingLegendRow -> Alignment.CenterVertically
        colKinds.any { it is RichColKind.Thumbnail } && colKinds.none { it is RichColKind.CompactRight } -> Alignment.Top
        isMediaRow -> Alignment.CenterVertically
        else -> Alignment.Top
    }
    val txLineCol = surfaceSubtleBorder(surfaceBgHex)
    val txSecondaryInk = surfaceSecondaryInk(surfaceBgHex)

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .then(
                when {
                    isTransactionRow -> Modifier
                        .drawBehind {
                            val stroke = 1.dp.toPx()
                            drawLine(
                                color = txLineCol,
                                start = Offset(0f, size.height - stroke / 2f),
                                end = Offset(size.width, size.height - stroke / 2f),
                                strokeWidth = stroke,
                            )
                        }
                        .padding(vertical = 7.dp)
                    isStepBar -> Modifier.padding(vertical = 6.dp)
                    isKvRow -> Modifier.padding(vertical = 4.dp)
                    isMediaRow -> Modifier.padding(vertical = 4.dp)
                    else -> Modifier
                },
            ),
        horizontalArrangement = Arrangement.spacedBy(gapDp.dp),
        verticalAlignment = rowVerticalAlign,
    ) {
        cols.forEachIndexed { ci, colBlocks ->
            val kind = colKinds[ci]
            val visible = colBlocks.filterNot { it.isVisiblyEmpty() }
            when (kind) {
                is RichColKind.Icon -> {
                    val cw = kind.sizeDp.coerceIn(24f, 56f)
                    Column(
                        modifier = Modifier.width(cw.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(3.dp),
                    ) {
                        visible.forEachIndexed { bi, inner ->
                            RenderDocBlock(
                                panelId = panelId,
                                blockId = "$blockId-col$ci-$bi",
                                block = inner,
                                mode = mode,
                                availWidthDp = cw,
                                surfaceBgHex = surfaceBgHex,
                                inheritedFg = inheritedFg,
                                cardDepth = cardDepth,
                                fillWidth = false,
                                compactParagraph = false,
                                interactive = interactive,
                                store = store,
                            )
                        }
                    }
                }
                is RichColKind.Thumbnail -> {
                    val cw = effectiveThumbWidthDp(kind.widthDp, availWidthDp, hasCompactRight)
                    Column(
                        modifier = Modifier.width(cw.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        visible.forEachIndexed { bi, inner ->
                            RenderDocBlock(
                                panelId = panelId,
                                blockId = "$blockId-col$ci-$bi",
                                block = inner,
                                mode = mode,
                                availWidthDp = cw,
                                surfaceBgHex = surfaceBgHex,
                                inheritedFg = inheritedFg,
                                cardDepth = cardDepth,
                                fillWidth = false,
                                compactParagraph = false,
                                interactive = interactive,
                                store = store,
                            )
                        }
                    }
                }
                is RichColKind.CompactLead -> {
                    val cw = kind.widthDp
                    Column(
                        modifier = Modifier.width(cw.dp),
                        horizontalAlignment = Alignment.Start,
                        verticalArrangement = Arrangement.spacedBy(2.dp),
                    ) {
                        visible.forEachIndexed { bi, inner ->
                            RenderDocBlock(
                                panelId = panelId,
                                blockId = "$blockId-col$ci-$bi",
                                block = inner,
                                mode = mode,
                                availWidthDp = cw,
                                surfaceBgHex = surfaceBgHex,
                                inheritedFg = inheritedFg,
                                cardDepth = cardDepth,
                                fillWidth = true,
                                compactParagraph = false,
                                interactive = interactive,
                                store = store,
                            )
                        }
                    }
                }
                is RichColKind.CompactRight -> {
                    if (!hasFlexible) {
                        Column(
                            modifier = Modifier.weight(1f),
                            horizontalAlignment = Alignment.End,
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            visible.forEachIndexed { bi, inner ->
                                val rowFg = if (isTransactionRow && bi > 0) txSecondaryInk else inheritedFg
                                RenderDocBlock(
                                    panelId = panelId,
                                    blockId = "$blockId-col$ci-$bi",
                                    block = inner,
                                    mode = mode,
                                    availWidthDp = flexColW,
                                    surfaceBgHex = surfaceBgHex,
                                    inheritedFg = rowFg,
                                    cardDepth = cardDepth,
                                    fillWidth = true,
                                    compactParagraph = false,
                                    interactive = interactive,
                                    store = store,
                                )
                            }
                        }
                    } else {
                        val maxW = compactMaxWidths[ci]
                        // Unweighted child in Row MUST NOT contain fillMaxWidth() children;
                        // setting fillWidth = false lets text measure to its intrinsic width up to
                        // maxW so flexible sibling columns get all remaining horizontal space.
                        Column(
                            modifier = Modifier.widthIn(max = maxW.dp),
                            horizontalAlignment = Alignment.End,
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            visible.forEachIndexed { bi, inner ->
                                val rowFg = if (isTransactionRow && bi > 0) txSecondaryInk else inheritedFg
                                RenderDocBlock(
                                    panelId = panelId,
                                    blockId = "$blockId-col$ci-$bi",
                                    block = inner,
                                    mode = mode,
                                    availWidthDp = maxW,
                                    surfaceBgHex = surfaceBgHex,
                                    inheritedFg = rowFg,
                                    cardDepth = cardDepth,
                                    fillWidth = false,
                                    compactParagraph = false,
                                    interactive = interactive,
                                    store = store,
                                )
                            }
                        }
                    }
                }
                is RichColKind.StepBadge -> {
                    Column(
                        modifier = Modifier.weight(1f),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        visible.forEachIndexed { bi, inner ->
                            RenderDocBlock(
                                panelId = panelId,
                                blockId = "$blockId-col$ci-$bi",
                                block = inner,
                                mode = mode,
                                availWidthDp = flexColW,
                                surfaceBgHex = surfaceBgHex,
                                inheritedFg = inheritedFg,
                                cardDepth = cardDepth,
                                fillWidth = true,
                                compactParagraph = true,
                                interactive = interactive,
                                store = store,
                            )
                        }
                    }
                }
                is RichColKind.Flexible -> {
                    Column(
                        modifier = Modifier.weight(1f),
                        horizontalAlignment = Alignment.Start,
                        verticalArrangement = Arrangement.spacedBy(
                            when {
                                isTransactionRow || isListItemRow -> 2.dp
                                isMediaRow -> 4.dp
                                else -> 7.dp
                            },
                        ),
                    ) {
                        visible.forEachIndexed { bi, inner ->
                            val rowFg = if (isTransactionRow && bi > 0) txSecondaryInk else inheritedFg
                            RenderDocBlock(
                                panelId = panelId,
                                blockId = "$blockId-col$ci-$bi",
                                block = inner,
                                mode = mode,
                                availWidthDp = flexColW,
                                surfaceBgHex = surfaceBgHex,
                                inheritedFg = rowFg,
                                cardDepth = cardDepth,
                                fillWidth = true,
                                compactParagraph = false,
                                interactive = interactive,
                                store = store,
                            )
                        }
                    }
                }
            }
        }
    }
}

// =============================================================================
// Inline Spans & Attachments Strip
// =============================================================================

@Composable
private fun RenderInlineSpans(
    panelId: Long,
    spans: List<InlineSpanDto>,
    fontSize: androidx.compose.ui.unit.TextUnit,
    lineHeight: androidx.compose.ui.unit.TextUnit,
    baseWeight: FontWeight,
    surfaceBgHex: Long,
    baseColor: Color,
    align: String,
    fillWidth: Boolean,
    truncate: Boolean = false,
    interactive: Boolean,
    store: CoreStore,
) {
    val density = LocalDensity.current
    val inlineContents = remember(panelId, spans, fontSize, interactive, density, surfaceBgHex) {
        val map = mutableMapOf<String, InlineTextContent>()
        spans.forEachIndexed { idx, span ->
            when (span) {
                is InlineSpanDto.InlineImage -> if (!span.localPath.isNullOrBlank()) {
                    val id = "iimg_$idx"
                    val dims = computeInlineImageSizeDp(span.width, span.height)
                    val wSp = with(density) { dims.widthDp.dp.toSp() }
                    val hSp = with(density) { dims.heightDp.dp.toSp() }
                    val cleanAlt = sanitizeImageAlt(span.alt)
                    map[id] = InlineTextContent(
                        placeholder = Placeholder(
                            width = wSp,
                            height = hSp,
                            placeholderVerticalAlign = PlaceholderVerticalAlign.TextCenter,
                        ),
                    ) {
                        val imgState = rememberLocalImageState(span.localPath)
                        val clickMod = if (interactive && !span.link.isNullOrBlank()) {
                            Modifier.clickable { store.openExternalUrl(span.link, panelId = panelId) }
                        } else {
                            Modifier
                        }
                        when (imgState) {
                            is DecodedImageState.Ready -> {
                                Image(
                                    bitmap = imgState.bitmap,
                                    contentDescription = cleanAlt.ifBlank { "Image" },
                                    contentScale = ContentScale.Fit,
                                    modifier = Modifier
                                        .size(width = dims.widthDp.dp, height = dims.heightDp.dp)
                                        .clip(RoundedCornerShape(3.dp))
                                        .then(clickMod),
                                )
                            }
                            is DecodedImageState.Failed -> {
                                if (cleanAlt.isNotBlank()) {
                                    Text(
                                        text = cleanAlt,
                                        fontSize = 10.sp,
                                        color = surfaceMutedInk(surfaceBgHex),
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        modifier = clickMod,
                                    )
                                }
                            }
                            is DecodedImageState.Loading -> {
                                Box(
                                    modifier = Modifier
                                        .size(width = dims.widthDp.dp, height = dims.heightDp.dp)
                                        .clip(RoundedCornerShape(3.dp))
                                        .background(surfaceCodeBg(surfaceBgHex))
                                        .then(clickMod),
                                )
                            }
                        }
                    }
                }
                is InlineSpanDto.Swatch -> {
                    val id = "sw_$idx"
                    val padStart = if (idx > 0) 6f else 0f
                    val padEnd = if (spans.size > 1) 4f else 0f
                    val totalW = 10f + padStart + padEnd
                    val wSp = with(density) { totalW.dp.toSp() }
                    val hSp = with(density) { 12.dp.toSp() }
                    map[id] = InlineTextContent(
                        placeholder = Placeholder(
                            width = wSp,
                            height = hSp,
                            placeholderVerticalAlign = PlaceholderVerticalAlign.TextCenter,
                        ),
                    ) {
                        Box(
                            modifier = Modifier
                                .fillMaxSize()
                                .padding(start = padStart.dp, end = padEnd.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(10.dp)
                                    .clip(RoundedCornerShape(2.5.dp))
                                    .background(Color(0xFF000000L or (span.color and 0xFFFFFFL)))
                                    .border(0.5.dp, Color(0x22000000), RoundedCornerShape(2.5.dp)),
                            )
                        }
                    }
                }
                is InlineSpanDto.Badge -> {
                    val id = "bdg_$idx"
                    val estW = (span.text.charCount() * 7.6f + 18f).coerceIn(36f, 180f)
                    val wSp = with(density) { estW.dp.toSp() }
                    val hSp = with(density) { 20.dp.toSp() }
                    val bgColor = Color(0xFF000000L or (span.bg and 0xFFFFFFL))
                    val inkColor = Color(0xFF000000L or ensureContrastHex(span.bg, span.color))
                    val pillFont = if (fontSize.value > 15f) 11.5.sp else 11.sp
                    map[id] = InlineTextContent(
                        placeholder = Placeholder(
                            width = wSp,
                            height = hSp,
                            placeholderVerticalAlign = PlaceholderVerticalAlign.TextCenter,
                        ),
                    ) {
                        Box(
                            modifier = Modifier.fillMaxSize(),
                            contentAlignment = Alignment.Center,
                        ) {
                            Box(
                                modifier = Modifier
                                    .clip(RoundedCornerShape(6.dp))
                                    .background(bgColor)
                                    .padding(horizontal = 6.dp, vertical = 1.5.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = span.text,
                                    fontSize = pillFont,
                                    fontWeight = FontWeight.Medium,
                                    color = inkColor,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                    }
                }
                else -> {}
            }
        }
        map
    }

    val codeBg = surfaceCodeBg(surfaceBgHex)
    val baseColorHex = baseColor.toRgbHex24()
    val annotated = remember(panelId, spans, surfaceBgHex, baseColor, baseColorHex, baseWeight, truncate, interactive) {
        buildAnnotatedString {
            spans.forEachIndexed { idx, span ->
                when (span) {
                    is InlineSpanDto.LineBreak -> append(if (truncate) " " else "\n")
                    is InlineSpanDto.InlineImage -> {
                        val cleanAlt = sanitizeImageAlt(span.alt)
                        val altText = if (cleanAlt.isNotBlank()) "[$cleanAlt]" else "…"
                        if (!span.localPath.isNullOrBlank()) {
                            appendInlineContent("iimg_$idx", altText)
                        } else if (span.failed) {
                            if (cleanAlt.isNotBlank()) append(cleanAlt)
                        } else if (cleanAlt.isNotBlank()) {
                            append(altText)
                        }
                    }
                    is InlineSpanDto.Swatch -> {
                        appendInlineContent("sw_$idx", "■")
                    }
                    is InlineSpanDto.Badge -> {
                        appendInlineContent("bdg_$idx", span.text)
                    }
                    is InlineSpanDto.Text -> {
                        val ink = Color(
                            0xFF000000L or resolveInlineSpanInkHex(
                                surfaceBgHex = surfaceBgHex,
                                baseColorHex = baseColorHex,
                                spanColor = span.color,
                                isCode = span.code,
                            ),
                        )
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
                            background = if (span.code) codeBg else Color.Unspecified,
                        )
                        val displayText = if (truncate) span.text.replace('\n', ' ').replace('\r', ' ') else span.text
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
                            append(displayText)
                            pop()
                        } else {
                            val start = length
                            append(displayText)
                            addStyle(style, start, length)
                        }
                    }
                }
            }
        }
    }

    BasicText(
        text = annotated,
        modifier = if (fillWidth) Modifier.fillMaxWidth() else Modifier,
        inlineContent = inlineContents,
        maxLines = if (truncate) 1 else Int.MAX_VALUE,
        overflow = if (truncate) TextOverflow.Ellipsis else TextOverflow.Clip,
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
    DisableSelection {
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
                                },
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
}
