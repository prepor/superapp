/**
 * Galaxy Fold 8 entry point, pure predictive Back priority resolver, and root Compose host.
 *
 * Sets up edge-to-edge monochrome system bars, `FoldPosture` observation, the
 * predictive Android Back priority chain, the shared `overviewT` GPU zoom spring,
 * and composes `UnifiedContinuousWorkspace`, `MruQuickSwitcherSheet`, `OverlayHost`,
 * and `BottomActionBar`.
 */
package dev.superapp.v2

import android.content.Intent
import android.graphics.Color as AndroidColor
import android.net.Uri
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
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
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController

enum class BackAction {
    DismissPanelMenu,
    DismissMruSwitcher,
    DismissOverlay,
    ExitOverview,
    BlurListFilter,
    ClearListMarks,
    ExitFullscreen,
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
    isFullscreen: Boolean = false,
    isCover: Boolean,
    sidebarOpen: Boolean,
    mainHasPanels: Boolean,
    mainFocusedIndex: Int,
    canNavBack: Boolean,
    showPanelMenu: Boolean = false,
): BackAction = when {
    showPanelMenu -> BackAction.DismissPanelMenu
    showMruSwitcher -> BackAction.DismissMruSwitcher
    overlay != "None" -> BackAction.DismissOverlay
    overviewOpen -> BackAction.ExitOverview
    focusedFilterActive -> BackAction.BlurListFilter
    focusedHasMarks -> BackAction.ClearListMarks
    isFullscreen -> BackAction.ExitFullscreen
    // Only dismiss Cover Sidebar when Main has panels; core keeps Sidebar open if Main is empty.
    isCover && sidebarOpen && mainHasPanels -> BackAction.CloseCoverSidebar
    isCover && mainFocusedIndex > 0 -> BackAction.StepCoverMainBack
    canNavBack -> BackAction.NavBack
    else -> BackAction.PassToSystem
}

class MainActivity : ComponentActivity() {
    private lateinit var store: CoreStore
    private val scrollStore = PanelScrollStore()
    private var pendingAttachmentTarget: Pair<Long, String>? = null

    private val openDocumentLauncher = registerForActivityResult(
        ActivityResultContracts.OpenDocument(),
    ) { uri ->
        val target = pendingAttachmentTarget
        pendingAttachmentTarget = null
        if (uri == null || target == null) return@registerForActivityResult
        val (panelId, draftId) = target
        lifecycleScope.launch {
            val picked = withContext(Dispatchers.IO) {
                MailPlatformBridge.copyUriToAttachmentCache(applicationContext, uri)
            }
            if (picked != null) {
                store.addDraftAttachment(panelId, draftId, picked)
            }
        }
    }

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
        store = CoreStore(
            appContext = applicationContext,
            onPickAttachmentRequest = { panelId, draftId ->
                pendingAttachmentTarget = panelId to draftId
                openDocumentLauncher.launch(arrayOf("*/*"))
            },
            onLaunchOAuthUrl = { url ->
                MailPlatformBridge.openOAuthUrl(this, url)
            },
            onRequestStoragePermission = {
                FilesPlatformBridge.launchAllFilesAccessSettings(this)
            },
        )
        lifecycleScope.launch {
            store.initMailEngineAsync()
            store.filesStoragePermissionChanged(FilesPlatformBridge.hasAllFilesAccess())
            handleIncomingIntent(intent)
        }

        setContent {
            val fold = rememberFoldGeometry(this)
            SuperappFoldShell(store = store, scrollStore = scrollStore, fold = fold)
        }
    }

    private var activityResumed: Boolean = false
    private var activityHasFocus: Boolean = false

    private fun syncWindowActive() {
        if (::store.isInitialized) {
            store.setWindowActive(activityResumed && activityHasFocus)
        }
    }

    override fun onResume() {
        super.onResume()
        activityResumed = true
        if (::store.isInitialized) {
            store.setMediaForeground(true)
        }
        syncWindowActive()
        if (::store.isInitialized) {
            store.filesStoragePermissionChanged(FilesPlatformBridge.hasAllFilesAccess())
            store.pollMailIfNeeded()
        }
    }

    override fun onDestroy() {
        if (::store.isInitialized) {
            if (isFinishing) {
                store.saveWorkspaceState(
                    scrollStore.captureForPersistence(
                        snapshot = store.snapshot.value,
                        density = resources.displayMetrics.density,
                    ),
                    flush = true,
                )
            }
            store.filesMediaCoordinator.releaseAll()
        }
        if (isFinishing) {
            if (::store.isInitialized) {
                store.releaseMedia()
            }
            OAuthKeepAliveService.stop(applicationContext)
        }
        super.onDestroy()
    }

    override fun onPause() {
        activityResumed = false
        if (::store.isInitialized) {
            store.setMediaForeground(false)
            store.saveWorkspaceState(
                scrollStore.captureForPersistence(
                    snapshot = store.snapshot.value,
                    density = resources.displayMetrics.density,
                ),
                flush = false,
            )
        }
        syncWindowActive()
        if (::store.isInitialized) {
            store.filesMediaCoordinator.pauseIfPlaying()
        }
        super.onPause()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        activityHasFocus = hasFocus
        syncWindowActive()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIncomingIntent(intent)
    }

    private fun handleIncomingIntent(intent: Intent?) {
        if (intent == null) return
        if ((intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) return
        val data = intent.data
        when (data?.scheme?.lowercase()) {
            "mailto" -> {
                val merged = mergeSendToExtras(data.toString(), intent)
                store.openMailtoUri(merged)
                consumeIntent(intent)
            }
            "dev.superapp.v2" -> when (data.path) {
                "/oauth2redirect" -> {
                    OAuthKeepAliveService.stop(applicationContext)
                    val code = data.getQueryParameter("code")
                    val state = data.getQueryParameter("state")
                    if (!code.isNullOrBlank() && !state.isNullOrBlank()) {
                        store.completeGmailOAuth(code, state)
                    }
                    consumeIntent(intent)
                }
                "/oauth2complete" -> {
                    OAuthKeepAliveService.stop(applicationContext)
                    store.pollMailIfNeeded()
                    consumeIntent(intent)
                }
            }
            else -> if (intent.action == Intent.ACTION_SENDTO) {
                val extraTo = intent.getStringArrayExtra(Intent.EXTRA_EMAIL)?.joinToString(",")
                if (!extraTo.isNullOrBlank()) {
                    val merged = mergeSendToExtras("mailto:${Uri.encode(extraTo)}", intent)
                    store.openMailtoUri(merged)
                    consumeIntent(intent)
                }
            }
        }
    }

    private fun mergeSendToExtras(baseUri: String, intent: Intent): String {
        val params = mutableListOf<String>()
        val lower = baseUri.lowercase()
        val extraTo = intent.getStringArrayExtra(Intent.EXTRA_EMAIL)?.joinToString(",")
        if (!extraTo.isNullOrBlank() && baseUri.equals("mailto:", ignoreCase = true)) {
            params.add("to=${Uri.encode(extraTo)}")
        }
        val extraCc = intent.getStringArrayExtra(Intent.EXTRA_CC)?.joinToString(",")
        if (!extraCc.isNullOrBlank() && !lower.contains("cc=")) {
            params.add("cc=${Uri.encode(extraCc)}")
        }
        val extraSubj = intent.getStringExtra(Intent.EXTRA_SUBJECT)
        if (!extraSubj.isNullOrBlank() && !lower.contains("subject=")) {
            params.add("subject=${Uri.encode(extraSubj)}")
        }
        val extraBody = intent.getStringExtra(Intent.EXTRA_TEXT)
        if (!extraBody.isNullOrBlank() && !lower.contains("body=")) {
            params.add("body=${Uri.encode(extraBody)}")
        }
        if (params.isEmpty()) return baseUri
        val sep = if (baseUri.contains('?')) "&" else "?"
        return baseUri + sep + params.joinToString("&")
    }

    private fun consumeIntent(intent: Intent) {
        intent.data = null
        intent.removeExtra(Intent.EXTRA_EMAIL)
        intent.removeExtra(Intent.EXTRA_CC)
        intent.removeExtra(Intent.EXTRA_SUBJECT)
        intent.removeExtra(Intent.EXTRA_TEXT)
    }
}

@Composable
private fun SuperappFoldShell(
    store: CoreStore,
    scrollStore: PanelScrollStore,
    fold: FoldGeometry,
) {
    val snapshot by store.snapshot
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    var showMruSwitcher by remember { mutableStateOf(false) }
    var menuPanelId by remember { mutableStateOf<Long?>(null) }
    val menuPanel = menuPanelId?.let { snapshot.panel(it) }
    val retainedMenuPanel = remember { object { var panel: PanelViewDto? = null } }
    SideEffect {
        if (menuPanel != null) {
            retainedMenuPanel.panel = menuPanel
        }
    }

    LaunchedEffect(snapshot.panels.keys, snapshot.loci) {
        scrollStore.prune(
            livePanelIds = snapshot.panels.keys.mapNotNull { it.toLongOrNull() }.toSet(),
            liveLocusIds = snapshot.loci.map { it.id }.toSet(),
        )
        if (menuPanelId != null && snapshot.panel(menuPanelId) == null) {
            menuPanelId = null
        }
    }
    LaunchedEffect(snapshot.focusedPanelId, snapshot.overlay, snapshot.overviewOpen) {
        scrollStore.syncFocusedPanel(
            focusedPanelId = snapshot.focusedPanelId,
            overlay = snapshot.overlay,
            overviewOpen = snapshot.overviewOpen,
        )
    }

    // Auto-dismiss local ephemeral sheets whenever an overlay/Overview opens or Locus changes,
    // and pause/release any playing Files media when entering Overview (preserving playback position).
    LaunchedEffect(snapshot.overlay, snapshot.overviewOpen) {
        if (snapshot.overlay != "None" || snapshot.overviewOpen) {
            showMruSwitcher = false
            menuPanelId = null
        }
        if (snapshot.overviewOpen) {
            store.filesMediaCoordinator.activePlayingPanelId()?.let { pid ->
                store.filesPauseMediaOffscreen(pid)
            }
        }
    }
    LaunchedEffect(snapshot.activeLocus) {
        showMruSwitcher = false
        menuPanelId = null
    }
    LaunchedEffect(fold.isCover) {
        store.setViewportPosture(if (fold.isCover) "fold_cover" else "fold_inner")
    }
    // Keep zero-spin wake/autosave polling active even when unfocused (e.g. Fold split-screen)
    // so coalesced mail updates & draft saves still apply while auto-read dwell stays strictly paused!
    LaunchedEffect(store) {
        while (true) {
            store.pollMailIfNeeded()
            delay(store.recommendedPollIntervalMs())
        }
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
        isFullscreen = snapshot.fullscreenPanelId != null,
        isCover = fold.isCover,
        sidebarOpen = activeLocus?.sidebarOpen == true,
        mainHasPanels = activeLocus?.mainPanelIds?.isNotEmpty() == true,
        mainFocusedIndex = activeLocus?.mainFocusedIndex ?: 0,
        canNavBack = snapshot.canNavBack,
        showPanelMenu = menuPanel != null,
    )

    BackHandler(enabled = backAction != BackAction.PassToSystem) {
        when (backAction) {
            BackAction.DismissPanelMenu -> menuPanelId = null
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
            BackAction.ExitFullscreen -> store.exitFullscreen()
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

    CompositionLocalProvider(
        LocalPanelScrollStore provides scrollStore,
        LocalOpenPanelMenu provides { pid ->
            showMruSwitcher = false
            menuPanelId = pid
        },
    ) {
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
                localModalOpen = showMruSwitcher || menuPanel != null,
                onDismissLocalModals = {
                    showMruSwitcher = false
                    menuPanelId = null
                },
                onOpenMruSwitcher = {
                    menuPanelId = null
                    showMruSwitcher = true
                },
            )
        }

        // Per-panel Action Sheet (`⋯` in any panel corner: Ask Agent with panel, Copy Context,
        // Move Main ↔ Sidebar, Extract, Fullscreen, Mark All, Local Undo/Redo). Mounted in the
        // root Box so its scrim covers BottomActionBar too (zero cross-panel taps behind the sheet).
        androidx.compose.animation.AnimatedVisibility(
            visible = menuPanel != null,
            enter = fadeIn(tween(110)),
            exit = if (snapshot.overlay != "None") ExitTransition.None else fadeOut(tween(110)),
        ) {
            val sheetPanel = menuPanel ?: retainedMenuPanel.panel
            if (sheetPanel != null) {
                PanelMenuSheet(
                    panel = sheetPanel,
                    snapshot = snapshot,
                    fold = fold,
                    store = store,
                    interactive = menuPanel != null,
                    onDismiss = { menuPanelId = null },
                )
            }
        }
    }
    }
}
