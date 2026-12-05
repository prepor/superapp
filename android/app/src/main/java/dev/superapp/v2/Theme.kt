/**
 * True neutral monochrome light visual tokens (`SuperappColors`, `SuperappDimens`)
 * matching desktop `theme.rs`, plus a lightweight `BasicText`-backed `Text` wrapper
 * so the Android app stays completely free of Material3 dependencies.
 */
package dev.superapp.v2

import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp

@Composable
fun Text(
    text: String,
    modifier: Modifier = Modifier,
    color: Color = SuperappColors.Ink,
    fontSize: TextUnit = TextUnit.Unspecified,
    fontWeight: FontWeight? = null,
    fontFamily: FontFamily? = SuperappColors.Sans,
    letterSpacing: TextUnit = TextUnit.Unspecified,
    textDecoration: TextDecoration? = null,
    textAlign: TextAlign = TextAlign.Unspecified,
    lineHeight: TextUnit = TextUnit.Unspecified,
    overflow: TextOverflow = TextOverflow.Clip,
    softWrap: Boolean = true,
    maxLines: Int = Int.MAX_VALUE,
) {
    BasicText(
        text = text,
        modifier = modifier,
        style = TextStyle(
            color = color,
            fontSize = fontSize,
            fontWeight = fontWeight,
            fontFamily = fontFamily,
            letterSpacing = letterSpacing,
            textDecoration = textDecoration,
            textAlign = textAlign,
            lineHeight = lineHeight,
        ),
        overflow = overflow,
        softWrap = softWrap,
        maxLines = maxLines,
    )
}

/**
 * Superapp v2 True Monochrome Light Visual Identity (matches desktop `theme.rs`).
 * Dark mode is intentionally omitted; surgical color is strictly reserved for Vermilion alerts
 * and Signal Blue unread dots.
 */
object SuperappColors {
    val Canvas = Color(0xFFF2F2F2)
    val SidebarBg = Color(0xFFEBEBEB)
    val Surface = Color(0xFFFFFFFF)
    val SurfacePreview = Color(0xFFFAFAFA)
    val InsetBg = Color(0xFFF5F5F5)
    val CursorBg = Color(0xFFEAEAEA)

    val Ink = Color(0xFF111111)
    val InkSecondary = Color(0xFF525252)
    val InkMuted = Color(0xFF8A8A8A)
    val InkInverse = Color(0xFFFFFFFF)

    val Border = Color(0xFFE0E0E0)
    val BorderSubtle = Color(0xFFEBEBEB)
    val BorderFocused = Color(0xFF181818)
    val BorderPreview = Color(0xFFBCBCBC)

    val FooterBg = Color(0xFFF8F8F8)
    val OverlayBg = Color(0xFFFFFFFF)
    val Scrim = Color(0x52111111)
    val TagBg = Color(0xFFEDEDED)
    val PillTranslucentLight = Color(0xF2FFFFFF)

    // Surgical accents ONLY
    val Alert = Color(0xFFD9381E)
    val AlertSoft = Color(0x1AD9381E)
    val Signal = Color(0xFF1A56DB)

    val Mono = FontFamily.Monospace
    val Sans = FontFamily.SansSerif
}

object SuperappDimens {
    val BottomBarHeight = 56.dp
    val CardCorner = 14.dp
    val InnerCardCorner = 10.dp
    val PillCorner = 8.dp
    val OuterPadding = 10.dp
    val HingeGapFallback = 10.dp
    val TouchMin = 44.dp
}
