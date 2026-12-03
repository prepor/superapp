/**
 * Galaxy Fold 8 posture detection via Jetpack WindowManager (`androidx.window`).
 *
 * Maps live `FoldingFeature` / window width to `FoldGeometry`: Cover (`1 × 4u`) vs
 * Inner (`2 × 4u` straddling the physical hinge width).
 */
package dev.superapp.v2

import android.app.Activity
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker

/**
 * Galaxy Fold 8 physical screen posture:
 * - [Cover]: outer screen, 1 × 4-unit minimal panel slot.
 * - [Inner]: unfolded main screen, 2 × 4-unit panel slots straddling the center fold hinge.
 */
enum class FoldScreenMode {
    Cover,
    Inner,
}

data class FoldGeometry(
    val mode: FoldScreenMode,
    val widthDp: Dp,
    val heightDp: Dp,
    val hingeGapDp: Dp,
    val isHalfOpened: Boolean,
) {
    val isInner: Boolean get() = mode == FoldScreenMode.Inner
    val isCover: Boolean get() = mode == FoldScreenMode.Cover
}

@Composable
fun rememberFoldGeometry(activity: Activity): FoldGeometry {
    val config = LocalConfiguration.current
    val density = LocalDensity.current
    val widthDp = config.screenWidthDp.dp
    val heightDp = config.screenHeightDp.dp

    var foldingFeature by remember { mutableStateOf<FoldingFeature?>(null) }

    LaunchedEffect(activity) {
        WindowInfoTracker.getOrCreate(activity)
            .windowLayoutInfo(activity)
            .collect { layoutInfo ->
                foldingFeature = layoutInfo.displayFeatures
                    .filterIsInstance<FoldingFeature>()
                    .firstOrNull()
            }
    }

    val ff = foldingFeature
    val isInner = widthDp >= 580.dp || (ff != null && ff.orientation == FoldingFeature.Orientation.VERTICAL && widthDp >= 540.dp)
    val rawHingeDp = if (ff != null && ff.orientation == FoldingFeature.Orientation.VERTICAL) {
        with(density) { ff.bounds.width().toDp() }
    } else {
        0.dp
    }
    val hingeGap = if (isInner) maxOf(rawHingeDp, SuperappDimens.HingeGapFallback) else 0.dp

    return FoldGeometry(
        mode = if (isInner) FoldScreenMode.Inner else FoldScreenMode.Cover,
        widthDp = widthDp,
        heightDp = heightDp,
        hingeGapDp = hingeGap,
        isHalfOpened = ff?.state == FoldingFeature.State.HALF_OPENED,
    )
}
