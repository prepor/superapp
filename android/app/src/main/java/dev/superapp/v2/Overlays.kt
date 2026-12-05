/**
 * Monochrome modal sheets for Fold 8: `LauncherSheet` (with auto-focused IME search),
 * `SystemHelpSheet` (System panels, structural moves, Fold 8 touch guide),
 * `ContextInspectorSheet`, and `HistorySheet`.
 */
package dev.superapp.v2

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.key
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * Touch-native monochrome overlays: Launcher, System/Help Sheet, Panel Context Inspector,
 * and Navigational History.
 */
@Composable
fun OverlayHost(
    snapshot: AppSnapshot,
    fold: FoldGeometry,
    store: CoreStore,
) {
    when (snapshot.overlay) {
        "Launcher" -> LauncherSheet(snapshot, fold, store)
        "Help" -> SystemHelpSheet(snapshot, fold, store)
        "ContextInspector" -> ContextInspectorSheet(snapshot, fold, store)
        "History" -> HistorySheet(snapshot, fold, store)
        else -> Unit
    }
}

@Composable
private fun SheetBackdrop(
    fold: FoldGeometry,
    onDismiss: () -> Unit,
    content: @Composable () -> Unit,
) {
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current

    fun dismissCleanly() {
        focusManager.clearFocus()
        keyboardController?.hide()
        onDismiss()
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(SuperappColors.Scrim)
            .clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClick = ::dismissCleanly,
            )
            .padding(horizontal = if (fold.isCover) 12.dp else 48.dp, vertical = 18.dp),
        contentAlignment = if (fold.isCover) Alignment.BottomCenter else Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(max = if (fold.isCover) 560.dp else 640.dp)
                .clip(RoundedCornerShape(16.dp))
                .background(SuperappColors.OverlayBg)
                .border(1.dp, SuperappColors.BorderFocused, RoundedCornerShape(16.dp))
                // Consume touches on the sheet surface so taps on non-clickable areas never dismiss the modal.
                .clickable(
                    interactionSource = remember { MutableInteractionSource() },
                    indication = null,
                    onClick = {},
                ),
        ) {
            content()
        }
    }
}

// =============================================================================
// 1. Launcher Sheet (Open Templates, Switch Existing, Move to Sidebar, System Tools)
// =============================================================================

@Composable
private fun LauncherSheet(
    snapshot: AppSnapshot,
    fold: FoldGeometry,
    store: CoreStore,
) {
    val mainIsEmpty = snapshot.currentLocus()?.mainPanelIds?.isEmpty() == true
    val focusManager = LocalFocusManager.current
    val keyboardController = LocalSoftwareKeyboardController.current
    val focusRequester = remember { FocusRequester() }

    LaunchedEffect(Unit) {
        runCatching { focusRequester.requestFocus() }
        keyboardController?.show()
    }

    fun hideIme() {
        focusManager.clearFocus()
        keyboardController?.hide()
    }

    SheetBackdrop(fold = fold, onDismiss = { store.setOverlay("None") }) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            // Header row + quick jump to System/Help tools
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "LAUNCHER",
                    fontFamily = SuperappColors.Mono,
                    fontSize = 10.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    letterSpacing = 1.sp,
                    color = SuperappColors.InkMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    MonochromePillButton(
                        label = "System & Tools",
                        strong = false,
                        onClick = {
                            hideIme()
                            store.setOverlay("Help")
                        },
                    )
                    MonochromePillButton(
                        label = "Close",
                        strong = false,
                        onClick = {
                            hideIme()
                            store.setOverlay("None")
                        },
                    )
                }
            }

            // Live search input
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(10.dp))
                    .background(SuperappColors.InsetBg)
                    .border(1.dp, SuperappColors.BorderFocused, RoundedCornerShape(10.dp))
                    .padding(horizontal = 12.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = "›",
                    fontFamily = SuperappColors.Mono,
                    fontSize = 14.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = SuperappColors.Ink,
                )
                Box(modifier = Modifier.weight(1f)) {
                    if (snapshot.launcherQuery.isEmpty()) {
                        Text(
                            text = "Launch panel, switch existing, or open tool...",
                            color = SuperappColors.InkMuted,
                            fontSize = 13.5.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    BasicTextField(
                        value = snapshot.launcherQuery,
                        onValueChange = { store.setLauncherQuery(it) },
                        singleLine = true,
                        textStyle = TextStyle(
                            color = SuperappColors.Ink,
                            fontSize = 13.5.sp,
                            fontFamily = SuperappColors.Sans,
                        ),
                        cursorBrush = SolidColor(SuperappColors.Ink),
                        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                        keyboardActions = KeyboardActions(
                            onSearch = {
                                val first = snapshot.launcherItems.firstOrNull()
                                hideIme()
                                if (first != null) {
                                    val ex = first.existing
                                    if (ex != null) {
                                        store.switchExistingPanel(ex.panelId)
                                    } else {
                                        store.launchTemplate(first.kind, first.arg, "NewLocus")
                                    }
                                }
                            },
                        ),
                        modifier = Modifier
                            .fillMaxWidth()
                            .focusRequester(focusRequester),
                    )
                }
                if (snapshot.launcherQuery.isNotEmpty()) {
                    Text(
                        text = "×",
                        color = SuperappColors.Ink,
                        fontSize = 14.sp,
                        fontWeight = FontWeight.SemiBold,
                        modifier = Modifier
                            .clickable { store.setLauncherQuery("") }
                            .padding(horizontal = 6.dp, vertical = 2.dp),
                    )
                }
            }

            // Scrollable results
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false)
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                for (item in snapshot.launcherItems) {
                    val existing = item.existing
                    key(item.kind, item.arg, existing?.panelId) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(10.dp))
                                .background(SuperappColors.InsetBg)
                                .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(10.dp))
                                .padding(11.dp),
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        text = item.title,
                                        color = SuperappColors.Ink,
                                        fontSize = 14.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                    Text(
                                        text = item.subtitle,
                                        color = SuperappColors.InkSecondary,
                                        fontSize = 12.sp,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                                Text(
                                    text = item.kindLabel.uppercase(),
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 9.5.sp,
                                    color = SuperappColors.InkMuted,
                                    maxLines = 1,
                                )
                            }

                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .horizontalScroll(rememberScrollState()),
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                if (existing != null) {
                                    val loc = if (existing.inSidebar) {
                                        "Locus ${existing.locusIndex + 1} Sidebar"
                                    } else {
                                        "Locus ${existing.locusIndex + 1}"
                                    }
                                    val isBlankAgent = item.kind == "agent.session" && item.arg == "new"
                                    MonochromePillButton(
                                        label = "Switch ($loc)",
                                        strong = true,
                                        onClick = {
                                            hideIme()
                                            store.switchExistingPanel(existing.panelId)
                                        },
                                    )
                                    if (!isBlankAgent) {
                                        MonochromePillButton(
                                            label = "Ask Agent",
                                            strong = false,
                                            onClick = {
                                                hideIme()
                                                store.startAgentChatWithPanel(existing.panelId)
                                            },
                                        )
                                    }
                                    if (existing.inSidebar) {
                                        val curLocusId = snapshot.currentLocus()?.id
                                        if (curLocusId != null) {
                                            val moveLabel = if (existing.locusIndex == snapshot.activeLocus) {
                                                "Move → Main"
                                            } else {
                                                "Move → This Main"
                                            }
                                            MonochromePillButton(
                                                label = moveLabel,
                                                strong = false,
                                                onClick = {
                                                    hideIme()
                                                    store.setOverlay("None")
                                                    store.relocatePanel(existing.panelId, "LocusMain", curLocusId)
                                                },
                                            )
                                        }
                                    } else {
                                        MonochromePillButton(
                                            label = "Move → Sidebar",
                                            strong = false,
                                            onClick = {
                                                hideIme()
                                                store.moveExistingToSidebar(existing.panelId)
                                            },
                                        )
                                    }
                                    MonochromePillButton(
                                        label = "Extract Locus",
                                        strong = false,
                                        onClick = {
                                            hideIme()
                                            store.extractExistingToNewLocus(existing.panelId)
                                        },
                                    )
                                } else {
                                    MonochromePillButton(
                                        label = "+ New Locus",
                                        strong = true,
                                        onClick = {
                                            hideIme()
                                            store.launchTemplate(item.kind, item.arg, "NewLocus")
                                        },
                                    )
                                    MonochromePillButton(
                                        label = "Sidebar",
                                        strong = false,
                                        onClick = {
                                            hideIme()
                                            store.launchTemplate(item.kind, item.arg, "Sidebar")
                                        },
                                    )
                                    if (mainIsEmpty) {
                                        MonochromePillButton(
                                            label = "Open Main",
                                            strong = false,
                                            onClick = {
                                                hideIme()
                                                store.launchTemplate(item.kind, item.arg, "Main")
                                            },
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
}

// =============================================================================
// 2. System & Help Sheet (System Panels, Structural Actions, Fold 8 Touch Guide)
// =============================================================================

@Composable
private fun SystemHelpSheet(
    snapshot: AppSnapshot,
    fold: FoldGeometry,
    store: CoreStore,
) {
    val focusedPanel = snapshot.panel(snapshot.focusedPanelId)

    SheetBackdrop(fold = fold, onDismiss = { store.setOverlay("None") }) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "SYSTEM · GALAXY FOLD 8",
                        fontFamily = SuperappColors.Mono,
                        fontSize = 10.sp,
                        fontWeight = FontWeight.SemiBold,
                        letterSpacing = 1.sp,
                        color = SuperappColors.InkMuted,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = if (fold.isInner) {
                            "Inner 2×4u (${fold.widthDp.value.toInt()}dp)"
                        } else {
                            "Cover 1×4u (${fold.widthDp.value.toInt()}dp)"
                        },
                        fontSize = 18.sp,
                        fontWeight = FontWeight.Light,
                        color = SuperappColors.Ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                MonochromePillButton(
                    label = "Done",
                    strong = false,
                    onClick = { store.setOverlay("None") },
                )
            }

            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false)
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                // Navigation & Local Undo strip
                SectionTitle("NAVIGATION & PANEL")
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    MonochromePillButton(
                        label = "‹ Back",
                        strong = false,
                        enabled = snapshot.canNavBack,
                        onClick = {
                            store.setOverlay("None")
                            store.navBack()
                        },
                    )
                    MonochromePillButton(
                        label = "Forward ›",
                        strong = false,
                        enabled = snapshot.canNavForward,
                        onClick = {
                            store.setOverlay("None")
                            store.navForward()
                        },
                    )
                    MonochromePillButton(
                        label = "History (${snapshot.historyCount})",
                        strong = false,
                        onClick = { store.setOverlay("History") },
                    )
                    MonochromePillButton(
                        label = "Ask Agent",
                        strong = true,
                        onClick = {
                            store.setOverlay("None")
                            store.startAgentChatWithFocusedPanel()
                        },
                    )
                    if (focusedPanel != null) {
                        MonochromePillButton(
                            label = "Copy Context",
                            strong = false,
                            onClick = {
                                store.setOverlay("None")
                                store.copyFocusedContext()
                            },
                        )
                    }
                    MonochromePillButton(
                        label = "Context",
                        strong = false,
                        onClick = { store.setOverlay("ContextInspector") },
                    )
                }

                // Structural Panel Moves
                if (focusedPanel != null) {
                    val focusInSidebar = snapshot.currentLocus()?.focusInSidebar == true
                    val isFullscreen = snapshot.fullscreenPanelId != null
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        if (focusInSidebar) {
                            MonochromePillButton(
                                label = "Move → Main",
                                strong = false,
                                onClick = {
                                    store.setOverlay("None")
                                    store.moveSidebarToMain()
                                },
                            )
                        } else {
                            MonochromePillButton(
                                label = "Move → Sidebar",
                                strong = false,
                                onClick = {
                                    store.setOverlay("None")
                                    store.moveFocusedToSidebar()
                                },
                            )
                        }
                        MonochromePillButton(
                            label = "Extract → New Locus",
                            strong = false,
                            onClick = {
                                store.setOverlay("None")
                                store.extractFocusedToNewLocus()
                            },
                        )
                        if (fold.isInner || isFullscreen) {
                            MonochromePillButton(
                                label = if (isFullscreen) "Exit Fullscreen" else "Fullscreen",
                                strong = false,
                                onClick = {
                                    store.setOverlay("None")
                                    if (isFullscreen) store.exitFullscreen() else store.toggleFullscreen()
                                },
                            )
                        }
                    }
                }

                // System Panels
                SectionTitle("SYSTEM PANELS")
                SystemPanelRow(
                    title = "Device Sync",
                    subtitle = "End-to-end encrypted relay sync & paired devices",
                    onSidebar = { store.launchTemplate("system.sync", "overview", "Sidebar") },
                    onNewLocus = { store.launchTemplate("system.sync", "overview", "NewLocus") },
                )
                SystemPanelRow(
                    title = "Effects Log",
                    subtitle = if (snapshot.effectsFailed > 0) {
                        "${snapshot.effectsTotal} recorded · ${snapshot.effectsFailed} failed"
                    } else {
                        "${snapshot.effectsTotal} recorded isolated side effects"
                    },
                    alert = snapshot.effectsFailed > 0,
                    onSidebar = { store.openEffects(inSidebar = true) },
                    onNewLocus = { store.openEffects(inSidebar = false) },
                )
                SystemPanelRow(
                    title = "SQL Explorer",
                    subtitle = "Browse live SQLite tables & provenance queries",
                    onSidebar = { store.launchTemplate("sql.tables", "local", "Sidebar") },
                    onNewLocus = { store.launchTemplate("sql.tables", "local", "NewLocus") },
                )
                SystemPanelRow(
                    title = "Agent Sessions",
                    subtitle = "Inspect autonomous runs & transcripts",
                    onSidebar = { store.launchTemplate("agent.sessions", "all", "Sidebar") },
                    onNewLocus = { store.launchTemplate("agent.sessions", "all", "NewLocus") },
                )
                SystemPanelRow(
                    title = "Agent Settings",
                    subtitle = "Anthropic API key & default Claude model",
                    onSidebar = { store.launchTemplate("agent.settings", "anthropic", "Sidebar") },
                    onNewLocus = { store.launchTemplate("agent.settings", "anthropic", "NewLocus") },
                )
                SystemPanelRow(
                    title = "Custom Panels",
                    subtitle = "Agent-authored live QuickJS panels (macOS & Fold 8)",
                    onSidebar = { store.launchTemplate("custom.panels", "all", "Sidebar") },
                    onNewLocus = { store.launchTemplate("custom.panels", "all", "NewLocus") },
                )
                SystemPanelRow(
                    title = "Navigation History",
                    subtitle = "${snapshot.historyCount} chronological visits across Loci",
                    onSidebar = { store.launchTemplate("system.history", "all", "Sidebar") },
                    onNewLocus = { store.launchTemplate("system.history", "all", "NewLocus") },
                )

                // Demo error trigger (to inspect global actionable alerts)
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    MonochromePillButton(
                        label = "Simulate Sync Error",
                        strong = false,
                        alert = true,
                        onClick = {
                            store.setOverlay("None")
                            store.simulateSyncError()
                        },
                    )
                }

                // Foldable Touch Guide
                SectionTitle("TOUCH GESTURES (FOLD 8)")
                val tips = listOf(
                    "Cover (1×4u)" to "Swipe left/right between parent & child panels; tap row to open",
                    "Inner (2×4u)" to "Focused + Preview sit 4u | 4u across the fold; Sidebar pushes right-to-left",
                    "Multi-select" to "Long-press any row (3dp ink rail, no checkboxes); tap rows to toggle",
                    "Quick Locus" to "Swipe up on 1/3 for instant recent Locus; swipe right dock for siblings",
                    "MRU Preview" to "Long-press 1/3 for live-preview Locus switcher (Ctrl+Tab twin)",
                    "Sidebar" to "Tap right-edge ‹ pill or bottom sidebar chip; tap or scroll vertically along right dots rail",
                    "Panel Menu (⋯)" to "Tap ⋯ in any panel's top-right corner to Ask Agent with that panel, Copy Context, Move Main ↔ Sidebar, Fullscreen, or Mark All; tap × to close",
                    "Ask Agent" to "Tap ⋯ → Ask Agent on any panel, or + → Ask Agent on an open panel, or + Context inside any chat",
                    "Overview" to "Tap 1/3 for live zoom grid; hold & drag any panel to Main, sb, + New Locus, or × Close",
                )
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(10.dp))
                        .background(SuperappColors.InsetBg)
                        .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(10.dp))
                        .padding(12.dp),
                    verticalArrangement = Arrangement.spacedBy(7.dp),
                ) {
                    for ((k, v) in tips) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            Text(
                                text = k,
                                fontFamily = SuperappColors.Mono,
                                fontSize = 10.5.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = SuperappColors.Ink,
                                modifier = Modifier.fillMaxWidth(0.32f),
                            )
                            Text(
                                text = v,
                                fontSize = 12.sp,
                                lineHeight = 16.sp,
                                color = SuperappColors.InkSecondary,
                                modifier = Modifier.weight(1f),
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun SectionTitle(label: String) {
    Text(
        text = label,
        fontFamily = SuperappColors.Mono,
        fontSize = 10.sp,
        fontWeight = FontWeight.SemiBold,
        letterSpacing = 0.9.sp,
        color = SuperappColors.InkMuted,
    )
}

@Composable
private fun SystemPanelRow(
    title: String,
    subtitle: String,
    alert: Boolean = false,
    onSidebar: () -> Unit,
    onNewLocus: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .background(if (alert) SuperappColors.AlertSoft else SuperappColors.InsetBg)
            .border(
                1.dp,
                if (alert) SuperappColors.Alert.copy(alpha = 0.35f) else SuperappColors.BorderSubtle,
                RoundedCornerShape(10.dp),
            )
            .padding(horizontal = 12.dp, vertical = 9.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(modifier = Modifier.weight(1f).padding(end = 8.dp)) {
            Text(
                text = title,
                fontSize = 13.5.sp,
                fontWeight = FontWeight.SemiBold,
                color = if (alert) SuperappColors.Alert else SuperappColors.Ink,
            )
            Text(
                text = subtitle,
                fontSize = 11.5.sp,
                color = SuperappColors.InkSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            MonochromePillButton(label = "Sidebar", strong = false, onClick = onSidebar)
            MonochromePillButton(label = "Locus", strong = false, onClick = onNewLocus)
        }
    }
}

// =============================================================================
// 3. Panel Context Inspector (Identity, Parent/Child Graph, SQL Provenance)
// =============================================================================

@Composable
private fun ContextInspectorSheet(
    snapshot: AppSnapshot,
    fold: FoldGeometry,
    store: CoreStore,
) {
    val ctx = snapshot.focusedContext
    SheetBackdrop(fold = fold, onDismiss = { store.setOverlay("None") }) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = ctx?.sourceLabel ?: "PANEL CONTEXT & SQL PROVENANCE",
                        fontFamily = SuperappColors.Mono,
                        fontSize = 10.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = SuperappColors.InkMuted,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = ctx?.title ?: "No focused panel",
                        fontSize = 19.sp,
                        fontWeight = FontWeight.Light,
                        color = SuperappColors.Ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    if (ctx != null && ctx.canJumpToPanel) {
                        MonochromePillButton(
                            label = "Go to Panel",
                            strong = true,
                            onClick = { store.jumpToInspectedPanel() },
                        )
                    }
                    if (ctx != null) {
                        MonochromePillButton(
                            label = "Copy MD",
                            strong = !ctx.canJumpToPanel,
                            onClick = { store.copyInspectedContext() },
                        )
                    }
                    MonochromePillButton(
                        label = "Close",
                        strong = false,
                        onClick = { store.setOverlay("None") },
                    )
                }
            }

            if (ctx != null) {
                SelectionContainer {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .weight(1f, fill = false)
                            .verticalScroll(rememberScrollState()),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        ContextMetaRow("Identity", ctx.identity)
                        ContextMetaRow("Kind", ctx.kindLabel)
                        ContextMetaRow("About", ctx.about)
                        ContextMetaRow("Parent", ctx.parentTitle ?: "none (hierarchy root)")
                        ContextMetaRow(
                            "Child",
                            ctx.childTitle?.let { if (ctx.childIsPreview) "$it [preview]" else it } ?: "none",
                        )

                        if (ctx.markdown.isNotBlank()) {
                            SectionTitle(
                                if (ctx.isFrozen) "EXACT CONTEXT SENT TO AGENT (FROZEN)" else "CONTEXT PAYLOAD",
                            )
                            Column(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clip(RoundedCornerShape(10.dp))
                                    .background(SuperappColors.InsetBg)
                                    .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(10.dp))
                                    .padding(10.dp),
                            ) {
                                Text(
                                    text = ctx.markdown,
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 11.sp,
                                    lineHeight = 16.sp,
                                    color = SuperappColors.Ink,
                                )
                            }
                        }

                        if (ctx.sqlQueries.isNotEmpty()) {
                            SectionTitle("SQL QUERIES")
                            for (q in ctx.sqlQueries) {
                                Column(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .clip(RoundedCornerShape(10.dp))
                                        .background(SuperappColors.InsetBg)
                                        .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(10.dp))
                                        .padding(10.dp),
                                    verticalArrangement = Arrangement.spacedBy(4.dp),
                                ) {
                                    Text(
                                        text = "${q.name} · ${q.rowsReturned} rows",
                                        fontFamily = SuperappColors.Mono,
                                        fontSize = 10.5.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = SuperappColors.InkMuted,
                                    )
                                    Text(
                                        text = q.sql,
                                        fontFamily = SuperappColors.Mono,
                                        fontSize = 11.5.sp,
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

@Composable
private fun ContextMetaRow(label: String, value: String) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Text(
            text = label.uppercase(),
            fontFamily = SuperappColors.Mono,
            fontSize = 10.sp,
            fontWeight = FontWeight.SemiBold,
            color = SuperappColors.InkMuted,
            modifier = Modifier.fillMaxWidth(0.24f),
        )
        Text(
            text = value,
            fontSize = 12.5.sp,
            color = SuperappColors.Ink,
            modifier = Modifier.weight(1f),
        )
    }
}

// =============================================================================
// 4. Navigational History Sheet (Strictly independent of local panel undo!)
// =============================================================================

@Composable
private fun HistorySheet(
    snapshot: AppSnapshot,
    fold: FoldGeometry,
    store: CoreStore,
) {
    SheetBackdrop(fold = fold, onDismiss = { store.setOverlay("None") }) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "NAVIGATIONAL HISTORY",
                    fontFamily = SuperappColors.Mono,
                    fontSize = 10.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = SuperappColors.InkMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    MonochromePillButton(
                        label = "‹ Back",
                        strong = false,
                        enabled = snapshot.canNavBack,
                        onClick = { store.navBack() },
                    )
                    MonochromePillButton(
                        label = "Forward ›",
                        strong = false,
                        enabled = snapshot.canNavForward,
                        onClick = { store.navForward() },
                    )
                    MonochromePillButton(
                        label = "Close",
                        strong = false,
                        onClick = { store.setOverlay("None") },
                    )
                }
            }

            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false)
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                snapshot.history.asReversed().forEachIndexed { revIdx, entry ->
                    val realIdx = snapshot.history.size - 1 - revIdx
                    val isCurrent = realIdx == snapshot.historyCursor
                    key(entry.seq) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(9.dp))
                                .background(if (isCurrent) SuperappColors.Ink else SuperappColors.InsetBg)
                                .border(
                                    1.dp,
                                    if (isCurrent) SuperappColors.Ink else SuperappColors.BorderSubtle,
                                    RoundedCornerShape(9.dp),
                                )
                                .clickable { store.navJumpTo(realIdx) }
                                .padding(horizontal = 12.dp, vertical = 10.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = entry.title,
                                    fontSize = 13.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = if (isCurrent) SuperappColors.InkInverse else SuperappColors.Ink,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    text = "${entry.kindLabel} · Locus ${entry.locusIndex + 1}",
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 10.5.sp,
                                    color = if (isCurrent) {
                                        SuperappColors.InkInverse.copy(alpha = 0.72f)
                                    } else {
                                        SuperappColors.InkMuted
                                    },
                                )
                            }
                            if (isCurrent) {
                                Text(
                                    text = "NOW",
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 10.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = SuperappColors.InkInverse,
                                )
                            }
                        }
                    }
                }
                Spacer(modifier = Modifier.height(4.dp))
            }
        }
    }
}

// =============================================================================
// 5. Per-Panel Action Sheet (`⋯` top-right corner on ANY visible panel)
// =============================================================================

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun PanelMenuSheet(
    panel: PanelViewDto,
    snapshot: AppSnapshot,
    fold: FoldGeometry,
    store: CoreStore,
    interactive: Boolean = true,
    onDismiss: () -> Unit,
) {
    fun runOnce(action: () -> Unit) {
        if (!interactive) return
        onDismiss()
        action()
    }

    val activeLocus = snapshot.currentLocus()
    val inMain = activeLocus?.mainPanelIds?.contains(panel.id) == true
    val inSidebar = !inMain && activeLocus?.sidebarInfo?.let { sb ->
        sb.activePanel == panel.id ||
            sb.leftParentId == panel.id ||
            sb.rightChildId == panel.id ||
            sb.tabs.any { it.activePanelId == panel.id }
    } == true
    val isPanelFullscreen = snapshot.fullscreenPanelId == panel.id
    val isFocused = snapshot.focusedPanelId == panel.id
    val isPreview = snapshot.previewPanelId == panel.id
    val isBlankAgent = panel.kind == "agent.session" && panel.arg == "new"

    val locationLabel = when {
        isPanelFullscreen -> "Fullscreen"
        inSidebar -> "Sidebar"
        isPreview -> "Preview"
        isFocused -> "Focused"
        else -> "Main"
    }

    val listView = if (panel.customPanelGeneration == 0L) {
        (panel.bricks.firstOrNull { it is BrickDto.ListView } as? BrickDto.ListView)?.model
    } else {
        null
    }
    val editorBrick = if (panel.supportsLocalUndo) {
        panel.bricks.firstOrNull { it is BrickDto.Editor } as? BrickDto.Editor
    } else {
        null
    }

    SheetBackdrop(fold = fold, onDismiss = { if (interactive) onDismiss() }) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.Top,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "${panel.kindLabel.uppercase()} · ${locationLabel.uppercase()}",
                        fontFamily = SuperappColors.Mono,
                        fontSize = 10.sp,
                        fontWeight = FontWeight.SemiBold,
                        letterSpacing = 0.9.sp,
                        color = SuperappColors.InkMuted,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = panel.title,
                        fontSize = 18.sp,
                        lineHeight = 23.sp,
                        fontWeight = FontWeight.Light,
                        color = SuperappColors.Ink,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                MonochromePillButton(
                    label = "Done",
                    strong = false,
                    onClick = { if (interactive) onDismiss() },
                )
            }

            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false)
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                SectionTitle("AGENT & CONTEXT")
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if (!isBlankAgent) {
                        MonochromePillButton(
                            label = "Ask Agent with Panel",
                            strong = true,
                            onClick = { runOnce { store.startAgentChatWithPanel(panel.id) } },
                        )
                    }
                    MonochromePillButton(
                        label = "Copy Context",
                        strong = false,
                        onClick = { runOnce { store.copyPanelContext(panel.id) } },
                    )
                    MonochromePillButton(
                        label = "Inspect Context",
                        strong = false,
                        onClick = { runOnce { store.inspectLivePill(panel.kind, panel.arg) } },
                    )
                }

                SectionTitle("PLACEMENT")
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if (!isFocused) {
                        MonochromePillButton(
                            label = "Focus Panel",
                            strong = false,
                            onClick = { runOnce { store.focusPanel(panel.id) } },
                        )
                    }
                    if (activeLocus != null) {
                        if (inSidebar) {
                            MonochromePillButton(
                                label = "Move → Main",
                                strong = false,
                                onClick = { runOnce { store.relocatePanel(panel.id, "LocusMain", activeLocus.id) } },
                            )
                        } else if (inMain) {
                            MonochromePillButton(
                                label = "Move → Sidebar",
                                strong = false,
                                onClick = { runOnce { store.relocatePanel(panel.id, "LocusSidebar", activeLocus.id) } },
                            )
                        }
                    }
                    MonochromePillButton(
                        label = "Extract → New Locus",
                        strong = false,
                        onClick = { runOnce { store.relocatePanel(panel.id, "NewLocus", null) } },
                    )
                    if (fold.isInner || isPanelFullscreen) {
                        MonochromePillButton(
                            label = if (isPanelFullscreen) "Exit Fullscreen" else "Fullscreen",
                            strong = false,
                            onClick = { runOnce { store.togglePanelFullscreen(panel.id) } },
                        )
                    }
                }

                if (listView != null && (listView.rows.isNotEmpty() || listView.markedCount > 0)) {
                    val visibleRows = listView.rows
                    val allVisibleMarked = visibleRows.isNotEmpty() && visibleRows.all { it.isMarked }
                    SectionTitle("SELECTION")
                    FlowRow(
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        if (visibleRows.isNotEmpty()) {
                            MonochromePillButton(
                                label = if (allVisibleMarked) {
                                    "Unmark All (${visibleRows.size})"
                                } else {
                                    "Mark All (${visibleRows.size})"
                                },
                                strong = false,
                                onClick = { runOnce { store.runPanelAction(panel.id, "list.mark_all") } },
                            )
                        }
                        if (listView.markedCount > 0) {
                            MonochromePillButton(
                                label = "Clear Marks (${listView.markedCount})",
                                strong = false,
                                onClick = { runOnce { store.clearListMarks(panel.id) } },
                            )
                        }
                    }
                }

                if (editorBrick != null && (editorBrick.canUndo || editorBrick.canRedo)) {
                    SectionTitle("EDITING")
                    FlowRow(
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        MonochromePillButton(
                            label = "Undo",
                            strong = false,
                            enabled = editorBrick.canUndo,
                            onClick = { runOnce { store.localUndoPanel(panel.id) } },
                        )
                        MonochromePillButton(
                            label = "Redo",
                            strong = false,
                            enabled = editorBrick.canRedo,
                            onClick = { runOnce { store.localRedoPanel(panel.id) } },
                        )
                    }
                }

                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(1.dp)
                        .background(SuperappColors.BorderSubtle),
                )
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.End,
                ) {
                    MonochromePillButton(
                        label = "Close Panel",
                        strong = false,
                        alert = true,
                        onClick = { runOnce { store.closePanel(panel.id) } },
                    )
                }
            }
        }
    }
}
