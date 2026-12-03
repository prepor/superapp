/**
 * Galaxy Fold 8 entry point, pure predictive Back priority resolver, and root Compose host.
 *
 * Sets up edge-to-edge monochrome system bars, `FoldPosture` observation, the
 * predictive Android Back priority chain, the shared `overviewT` GPU zoom spring,
 * and composes `UnifiedContinuousWorkspace`, `MruQuickSwitcherSheet`, `OverlayHost`,
 * and `BottomActionBar`.
 */
package dev.superapp.v2

import android.graphics.Color as AndroidColor
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController

enum class BackAction {
    DismissMruSwitcher,
    DismissOverlay,
    ExitOverview,
    BlurListFilter,
    ClearListMarks,
    CloseCoverSidebar,
    StepCoverMainBack,
    NavBack,
    PassToSystem,
}

/**
 * Pure Fold 8 predictive Back priority chain (matching `docs/DESIGN.md` §2).
 * Extracted so JVM unit tests can assert every priority edge directly.
 */
fun resolveBackAction(
    showMruSwitcher: Boolean,
    overlay: String,
    overviewOpen: Boolean,
    focusedFilterActive: Boolean,
    focusedHasMarks: Boolean,
    isCover: Boolean,
    sidebarOpen: Boolean,
    mainHasPanels: Boolean,
    mainFocusedIndex: Int,
    canNavBack: Boolean,
): BackAction = when {
    showMruSwitcher -> BackAction.DismissMruSwitcher
    overlay != "None" -> BackAction.DismissOverlay
    overviewOpen -> BackAction.ExitOverview
    focusedFilterActive -> BackAction.BlurListFilter
    focusedHasMarks -> BackAction.ClearListMarks
    // Only dismiss Cover Sidebar when Main has panels; core keeps Sidebar open if Main is empty.
    isCover && sidebarOpen && mainHasPanels -> BackAction.CloseCoverSidebar
    isCover && mainFocusedIndex > 0 -> BackAction.StepCoverMainBack
    canNavBack -> BackAction.NavBack
    else -> BackAction.PassToSystem
}

class MainActivity : ComponentActivity() {
    private lateinit var store: CoreStore

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.light(
                AndroidColor.TRANSPARENT,
                AndroidColor.TRANSPARENT,
            ),
            navigationBarStyle = SystemBarStyle.light(
                AndroidColor.TRANSPARENT,
                AndroidColor.TRANSPARENT,
            ),
        )
        store = CoreStore(applicationContext)

        setContent {
            val fold = rememberFoldGeometry(this)
            SuperappFoldShell(store = store, fold = fold)
        }
    }
}

@Composable
private fun SuperappFoldShell(
    store: CoreStore,
    fold: FoldGeometry,
) {
    val snapshot by store.snapshot
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    var showMruSwitcher by remember { mutableStateOf(false) }

    // Auto-dismiss local MRU Quick-Switcher whenever an overlay/Overview opens or Locus changes.
    LaunchedEffect(snapshot.overlay, snapshot.overviewOpen) {
        if (snapshot.overlay != "None" || snapshot.overviewOpen) {
            showMruSwitcher = false
        }
    }
    LaunchedEffect(snapshot.activeLocus) {
        showMruSwitcher = false
    }

    val activeLocus = snapshot.currentLocus()
    val focusedPanel = snapshot.panel(snapshot.focusedPanelId)
    val focusedFilterActive = focusedPanel?.bricks?.any {
        it is BrickDto.ListView && it.model.filterFocused
    } == true
    val focusedHasMarks = focusedPanel?.bricks?.any {
        it is BrickDto.ListView && it.model.markedCount > 0
    } == true

    val backAction = resolveBackAction(
        showMruSwitcher = showMruSwitcher,
        overlay = snapshot.overlay,
        overviewOpen = snapshot.overviewOpen,
        focusedFilterActive = focusedFilterActive,
        focusedHasMarks = focusedHasMarks,
        isCover = fold.isCover,
        sidebarOpen = activeLocus?.sidebarOpen == true,
        mainHasPanels = activeLocus?.mainPanelIds?.isNotEmpty() == true,
        mainFocusedIndex = activeLocus?.mainFocusedIndex ?: 0,
        canNavBack = snapshot.canNavBack,
    )

    BackHandler(enabled = backAction != BackAction.PassToSystem) {
        when (backAction) {
            BackAction.DismissMruSwitcher -> showMruSwitcher = false
            BackAction.DismissOverlay -> {
                focusManager.clearFocus()
                keyboardController?.hide()
                store.setOverlay("None")
            }
            BackAction.ExitOverview -> store.setOverviewOpen(false)
            BackAction.BlurListFilter -> {
                focusManager.clearFocus()
                keyboardController?.hide()
                if (focusedPanel != null) {
                    store.focusListFilter(focusedPanel.id, false)
                }
            }
            BackAction.ClearListMarks -> {
                if (focusedPanel != null) {
                    store.clearListMarks(focusedPanel.id)
                }
            }
            BackAction.CloseCoverSidebar -> store.setSidebarOpen(false)
            BackAction.StepCoverMainBack -> {
                if (activeLocus != null && activeLocus.mainFocusedIndex > 0) {
                    store.focusMainIndex(activeLocus.mainFocusedIndex - 1)
                }
            }
            BackAction.NavBack -> store.navBack()
            BackAction.PassToSystem -> Unit
        }
    }

    // Continuous GPU zoom progress (0f = 1:1 active Locus, 1f = multi-column Overview grid).
    // Strictly read inside GPU graphicsLayer lambdas -> zero recompositions per animation frame!
    val overviewT = animateFloatAsState(
        targetValue = if (snapshot.overviewOpen) 1f else 0f,
        animationSpec = spring(
            dampingRatio = Spring.DampingRatioNoBouncy,
            stiffness = 380f,
        ),
        label = "continuousOverviewZoom",
    )

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(SuperappColors.Canvas)
            .statusBarsPadding()
            .navigationBarsPadding()
            .imePadding(),
    ) {
        Column(modifier = Modifier.fillMaxSize()) {
            // Edge-to-edge Unified Continuous Spatial Workspace (ZERO top app bar!)
            BoxWithConstraints(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth(),
            ) {
                val stageW = maxWidth
                val stageH = maxHeight

                UnifiedContinuousWorkspace(
                    snapshot = snapshot,
                    fold = fold,
                    stageWidth = stageW,
                    stageHeight = stageH,
                    overviewT = overviewT,
                    store = store,
                    modifier = Modifier.fillMaxSize(),
                )

                // Touch MRU Quick-Switcher (Long-press `1/3` — mobile Ctrl+Tab hold!)
                androidx.compose.animation.AnimatedVisibility(
                    visible = showMruSwitcher,
                    enter = fadeIn(),
                    exit = fadeOut(),
                ) {
                    MruQuickSwitcherSheet(
                        snapshot = snapshot,
                        fold = fold,
                        stageWidth = stageW,
                        stageHeight = stageH,
                        store = store,
                        onDismiss = { showMruSwitcher = false },
                    )
                }

                // Modal Overlays (Launcher, System/Help, Context Inspector, Nav History)
                OverlayHost(
                    snapshot = snapshot,
                    fold = fold,
                    store = store,
                )
            }

            // Single-Row Thumb-Friendly Bottom Action Bar (ONLY persistent bar!)
            BottomActionBar(
                snapshot = snapshot,
                fold = fold,
                store = store,
                onOpenMruSwitcher = { showMruSwitcher = true },
            )
        }
    }
}
