package dev.superapp.v2

import android.graphics.Color as AndroidColor
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.animation.AnimatedVisibility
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
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController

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
    var relocateLocusId by remember { mutableStateOf<Long?>(null) }

    val activeLocus = snapshot.currentLocus()
    val focusedPanel = snapshot.panel(snapshot.focusedPanelId)
    val focusedFilterActive = focusedPanel?.bricks?.any {
        it is BrickDto.ListView && it.model.filterFocused
    } == true
    val focusedHasMarks = focusedPanel?.bricks?.any {
        it is BrickDto.ListView && it.model.markedCount > 0
    } == true

    // Predictive Android Back handling tailored for Galaxy Fold 8
    val canHandleBack = showMruSwitcher ||
        relocateLocusId != null ||
        snapshot.overlay != "None" ||
        snapshot.overviewOpen ||
        focusedFilterActive ||
        focusedHasMarks ||
        (fold.isCover && activeLocus?.sidebarOpen == true) ||
        (fold.isCover && (activeLocus?.mainFocusedIndex ?: 0) > 0) ||
        snapshot.canNavBack

    BackHandler(enabled = canHandleBack) {
        when {
            showMruSwitcher -> showMruSwitcher = false
            relocateLocusId != null -> relocateLocusId = null
            snapshot.overlay != "None" -> store.setOverlay("None")
            snapshot.overviewOpen -> store.setOverviewOpen(false)
            focusedFilterActive -> {
                focusManager.clearFocus()
                keyboardController?.hide()
                store.focusListFilter(focusedPanel.id, false)
            }
            focusedHasMarks -> store.clearListMarks(focusedPanel.id)
            fold.isCover && activeLocus?.sidebarOpen == true -> store.setSidebarOpen(false)
            fold.isCover && activeLocus != null && activeLocus.mainFocusedIndex > 0 ->
                store.focusMainIndex(activeLocus.mainFocusedIndex - 1)
            snapshot.canNavBack -> store.navBack()
        }
    }

    // Isolate animation state reads strictly inside graphicsLayer lambdas (zero per-frame recomposition!)
    val overviewAlphaState = animateFloatAsState(
        targetValue = if (snapshot.overviewOpen) 1f else 0f,
        animationSpec = spring(
            dampingRatio = Spring.DampingRatioNoBouncy,
            stiffness = 640f,
        ),
        label = "overviewZoom",
    )
    val showLiveStage by remember(snapshot.overviewOpen) {
        derivedStateOf { !snapshot.overviewOpen || overviewAlphaState.value < 0.99f }
    }
    val showOverview by remember(snapshot.overviewOpen) {
        derivedStateOf { snapshot.overviewOpen || overviewAlphaState.value > 0.01f }
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(SuperappColors.Canvas)
            .statusBarsPadding()
            .navigationBarsPadding()
            .imePadding(),
    ) {
        Column(modifier = Modifier.fillMaxSize()) {
            // Edge-to-edge Workspace (ZERO top app bar!)
            BoxWithConstraints(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth(),
            ) {
                val stageW = maxWidth
                val stageH = maxHeight

                // 1:1 Live Active Locus Stage (gently zooms out during Overview transition)
                if (activeLocus != null && showLiveStage) {
                    Box(
                        modifier = Modifier
                            .fillMaxSize()
                            .graphicsLayer {
                                val a = overviewAlphaState.value
                                val liveScale = 1f - 0.07f * a
                                scaleX = liveScale
                                scaleY = liveScale
                                alpha = 1f - a
                            },
                    ) {
                        LocusLiveStage(
                            snapshot = snapshot,
                            locus = activeLocus,
                            fold = fold,
                            interactive = !snapshot.overviewOpen,
                            store = store,
                            modifier = Modifier.fillMaxSize(),
                        )
                    }
                }

                // Aspect-Preserving Multi-Column Live Overview Grid
                if (showOverview) {
                    Box(
                        modifier = Modifier
                            .fillMaxSize()
                            .graphicsLayer {
                                val a = overviewAlphaState.value
                                alpha = a
                                val ovScale = 0.94f + 0.06f * a
                                scaleX = ovScale
                                scaleY = ovScale
                            },
                    ) {
                        OverviewGrid(
                            snapshot = snapshot,
                            fold = fold,
                            stageWidth = stageW,
                            stageHeight = stageH,
                            store = store,
                            onRequestRelocateLocus = { loc -> relocateLocusId = loc.id },
                        )
                    }
                }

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

                // Structural Panel Relocation Sheet (Long-press / Move inside Overview)
                val relocLocus = relocateLocusId?.let { id ->
                    snapshot.loci.firstOrNull { it.id == id }
                }
                if (relocLocus != null) {
                    RelocatePanelSheet(
                        snapshot = snapshot,
                        sourceLocus = relocLocus,
                        store = store,
                        onDismiss = { relocateLocusId = null },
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
