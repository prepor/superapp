/**
 * JVM unit tests verifying Android `PanelScrollStore` hoisted text-input focus, caret/selection
 * preservation, and remount blur suppression across Main <-> Sidebar and Fullscreen transitions.
 */
package dev.superapp.v2

import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PanelInputFocusTest {
    @Test
    fun detectsInPlaceRemountsVsRealBlurs() {
        // Main -> Sidebar on same focused panel is a remount (preserve input focus)
        assertTrue(
            isPanelRemountingInPlace(
                focusedPanelId = 42L,
                fullscreenPanelId = null,
                focusInSidebar = true,
                overlay = "None",
                overviewOpen = false,
                panelId = 42L,
                inSidebar = false,
                isFullscreen = false,
            ),
        )
        // Fullscreen -> Sidebar on same focused panel is a remount
        assertTrue(
            isPanelRemountingInPlace(
                focusedPanelId = 42L,
                fullscreenPanelId = null,
                focusInSidebar = true,
                overlay = "None",
                overviewOpen = false,
                panelId = 42L,
                inSidebar = false,
                isFullscreen = true,
            ),
        )
        // Main -> Fullscreen on same focused panel is a remount
        assertTrue(
            isPanelRemountingInPlace(
                focusedPanelId = 42L,
                fullscreenPanelId = 42L,
                focusInSidebar = false,
                overlay = "None",
                overviewOpen = false,
                panelId = 42L,
                inSidebar = false,
                isFullscreen = false,
            ),
        )
        // Same slot (user tapped outside input inside same panel) -> real blur
        assertFalse(
            isPanelRemountingInPlace(
                focusedPanelId = 42L,
                fullscreenPanelId = null,
                focusInSidebar = false,
                overlay = "None",
                overviewOpen = false,
                panelId = 42L,
                inSidebar = false,
                isFullscreen = false,
            ),
        )
        // Focus moved to another panel -> real blur
        assertFalse(
            isPanelRemountingInPlace(
                focusedPanelId = 99L,
                fullscreenPanelId = null,
                focusInSidebar = true,
                overlay = "None",
                overviewOpen = false,
                panelId = 42L,
                inSidebar = false,
                isFullscreen = false,
            ),
        )
        // Overlay or Overview opened -> real blur
        assertFalse(
            isPanelRemountingInPlace(
                focusedPanelId = 42L,
                fullscreenPanelId = null,
                focusInSidebar = true,
                overlay = "Help",
                overviewOpen = false,
                panelId = 42L,
                inSidebar = false,
                isFullscreen = false,
            ),
        )
        assertFalse(
            isPanelRemountingInPlace(
                focusedPanelId = 42L,
                fullscreenPanelId = null,
                focusInSidebar = true,
                overlay = "None",
                overviewOpen = true,
                panelId = 42L,
                inSidebar = false,
                isFullscreen = false,
            ),
        )
    }

    @Test
    fun hoistedInputStorePreservesCaretSelectionActiveFieldAndPrunesClosedPanels() {
        val store = PanelScrollStore()

        // Preserve caret & selection across remount when text matches
        val edited = TextFieldValue("hello world", TextRange(2, 5))
        store.updateTextFieldValue(7L, "composer", edited)
        store.setInputFocused(7L, "composer")
        assertEquals(edited, store.textFieldValueFor(7L, "composer", "hello world"))
        assertTrue(store.isInputFocused(7L, "composer"))
        assertFalse(store.isInputFocused(7L, "picker"))

        // Switching to picker replaces activeInput so remount focuses picker, not composer
        store.setInputFocused(7L, "picker")
        assertTrue(store.isInputFocused(7L, "picker"))
        assertFalse(store.isInputFocused(7L, "composer"))

        // Sync with same focused panel keeps activeInput; changing panel or opening overlay clears it
        store.syncFocusedPanel(focusedPanelId = 7L, overlay = "None", overviewOpen = false)
        assertTrue(store.isInputFocused(7L, "picker"))
        store.syncFocusedPanel(focusedPanelId = 8L, overlay = "None", overviewOpen = false)
        assertNull(store.activeInput)

        // External text shrink clamps selection safely without throwing
        store.updateTextFieldValue(7L, "filter", TextFieldValue("abcdef", TextRange(4, 6)))
        val clamped = store.textFieldValueFor(7L, "filter", "ab")
        assertEquals("ab", clamped.text)
        assertEquals(TextRange(2, 2), clamped.selection)

        // Pruning drops closed panels
        store.setInputFocused(7L, "editor")
        store.prune(livePanelIds = setOf(8L), liveLocusIds = emptySet())
        assertNull(store.activeInput)
        val fresh = store.textFieldValueFor(7L, "composer", "hello world")
        assertEquals(TextRange(11, 11), fresh.selection)
    }
}
