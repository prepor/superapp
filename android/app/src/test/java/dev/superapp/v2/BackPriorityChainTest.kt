/**
 * JVM unit tests verifying the exact Fold 8 predictive Back priority chain
 * specified in `docs/DESIGN.md` §2, including the empty-Main Cover Sidebar guard.
 */
package dev.superapp.v2

import org.junit.Assert.assertEquals
import org.junit.Test

class BackPriorityChainTest {
    @Test
    fun enforcesStrictPriorityOrderFromTopmostToSystemExit() {
        assertEquals(
            BackAction.DismissPanelMenu,
            resolveBackAction(
                showMruSwitcher = true,
                overlay = "Launcher",
                overviewOpen = true,
                focusedFilterActive = true,
                focusedHasMarks = true,
                isCover = true,
                sidebarOpen = true,
                mainHasPanels = true,
                mainFocusedIndex = 2,
                canNavBack = true,
                showPanelMenu = true,
            ),
        )
        assertEquals(
            BackAction.DismissMruSwitcher,
            resolveBackAction(
                showMruSwitcher = true,
                overlay = "Launcher",
                overviewOpen = true,
                focusedFilterActive = true,
                focusedHasMarks = true,
                isCover = true,
                sidebarOpen = true,
                mainHasPanels = true,
                mainFocusedIndex = 2,
                canNavBack = true,
            ),
        )
        assertEquals(
            BackAction.DismissOverlay,
            resolveBackAction(
                showMruSwitcher = false,
                overlay = "Launcher",
                overviewOpen = true,
                focusedFilterActive = true,
                focusedHasMarks = true,
                isCover = true,
                sidebarOpen = true,
                mainHasPanels = true,
                mainFocusedIndex = 2,
                canNavBack = true,
            ),
        )
        assertEquals(
            BackAction.ExitOverview,
            resolveBackAction(
                showMruSwitcher = false,
                overlay = "None",
                overviewOpen = true,
                focusedFilterActive = true,
                focusedHasMarks = true,
                isCover = true,
                sidebarOpen = true,
                mainHasPanels = true,
                mainFocusedIndex = 2,
                canNavBack = true,
            ),
        )
        assertEquals(
            BackAction.BlurListFilter,
            resolveBackAction(
                showMruSwitcher = false,
                overlay = "None",
                overviewOpen = false,
                focusedFilterActive = true,
                focusedHasMarks = true,
                isCover = true,
                sidebarOpen = true,
                mainHasPanels = true,
                mainFocusedIndex = 2,
                canNavBack = true,
            ),
        )
        assertEquals(
            BackAction.ClearListMarks,
            resolveBackAction(
                showMruSwitcher = false,
                overlay = "None",
                overviewOpen = false,
                focusedFilterActive = false,
                focusedHasMarks = true,
                isFullscreen = true,
                isCover = true,
                sidebarOpen = true,
                mainHasPanels = true,
                mainFocusedIndex = 2,
                canNavBack = true,
            ),
        )
        assertEquals(
            BackAction.ExitFullscreen,
            resolveBackAction(
                showMruSwitcher = false,
                overlay = "None",
                overviewOpen = false,
                focusedFilterActive = false,
                focusedHasMarks = false,
                isFullscreen = true,
                isCover = true,
                sidebarOpen = true,
                mainHasPanels = true,
                mainFocusedIndex = 2,
                canNavBack = true,
            ),
        )
        assertEquals(
            BackAction.ExitFullscreen,
            resolveBackAction(
                showMruSwitcher = false,
                overlay = "None",
                overviewOpen = false,
                focusedFilterActive = false,
                focusedHasMarks = false,
                isFullscreen = true,
                isCover = false,
                sidebarOpen = true,
                mainHasPanels = true,
                mainFocusedIndex = 2,
                canNavBack = true,
            ),
        )
        assertEquals(
            BackAction.CloseCoverSidebar,
            resolveBackAction(
                showMruSwitcher = false,
                overlay = "None",
                overviewOpen = false,
                focusedFilterActive = false,
                focusedHasMarks = false,
                isCover = true,
                sidebarOpen = true,
                mainHasPanels = true,
                mainFocusedIndex = 2,
                canNavBack = true,
            ),
        )
        // Regression test: when Main is empty, core refuses to close Sidebar; Back must
        // skip CloseCoverSidebar (avoiding a deadlock) and fall through cleanly to NavBack / PassToSystem.
        assertEquals(
            BackAction.NavBack,
            resolveBackAction(
                showMruSwitcher = false,
                overlay = "None",
                overviewOpen = false,
                focusedFilterActive = false,
                focusedHasMarks = false,
                isCover = true,
                sidebarOpen = true,
                mainHasPanels = false,
                mainFocusedIndex = 0,
                canNavBack = true,
            ),
        )
        assertEquals(
            BackAction.PassToSystem,
            resolveBackAction(
                showMruSwitcher = false,
                overlay = "None",
                overviewOpen = false,
                focusedFilterActive = false,
                focusedHasMarks = false,
                isCover = true,
                sidebarOpen = true,
                mainHasPanels = false,
                mainFocusedIndex = 0,
                canNavBack = false,
            ),
        )
        assertEquals(
            BackAction.StepCoverMainBack,
            resolveBackAction(
                showMruSwitcher = false,
                overlay = "None",
                overviewOpen = false,
                focusedFilterActive = false,
                focusedHasMarks = false,
                isCover = true,
                sidebarOpen = false,
                mainHasPanels = true,
                mainFocusedIndex = 2,
                canNavBack = true,
            ),
        )
        // On Inner screen, Cover-only steps are skipped straight to NavBack
        assertEquals(
            BackAction.NavBack,
            resolveBackAction(
                showMruSwitcher = false,
                overlay = "None",
                overviewOpen = false,
                focusedFilterActive = false,
                focusedHasMarks = false,
                isCover = false,
                sidebarOpen = true,
                mainHasPanels = true,
                mainFocusedIndex = 2,
                canNavBack = true,
            ),
        )
        assertEquals(
            BackAction.PassToSystem,
            resolveBackAction(
                showMruSwitcher = false,
                overlay = "None",
                overviewOpen = false,
                focusedFilterActive = false,
                focusedHasMarks = false,
                isCover = false,
                sidebarOpen = true,
                mainHasPanels = true,
                mainFocusedIndex = 2,
                canNavBack = false,
            ),
        )
    }
}
