package dev.superapp.v2

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class AgentAutoScrollTest {
    @Test
    fun `contentKey changes on transcript updates but ignores disclosure toggles`() {
        val baseTurn = ConversationTurnViewDto(
            id = "turn-1",
            isUser = false,
            text = "Initial reply",
            thinking = "Some thought",
            thinkingExpanded = false,
            calls = listOf(
                ToolCallCardViewDto(
                    callId = "call-10",
                    runId = "run-1",
                    actionName = "sql.query",
                    summaryLabel = "SELECT 1",
                    inputJson = "{}",
                    status = "done",
                    expanded = false,
                )
            ),
        )
        val conv1 = ConversationViewDto(chatId = "chat-1", turns = listOf(baseTurn))
        val keys1 = computeAgentScrollKeys(conv1, null)

        // Toggling thinking & tool call expanded changes disclosureKey only.
        val convToggled = ConversationViewDto(
            chatId = "chat-1",
            turns = listOf(
                baseTurn.copy(
                    thinkingExpanded = true,
                    calls = listOf(baseTurn.calls[0].copy(expanded = true)),
                )
            ),
        )
        val keysToggled = computeAgentScrollKeys(convToggled, null)
        assertEquals(keys1.contentKey, keysToggled.contentKey)
        assertNotEquals(keys1.disclosureKey, keysToggled.disclosureKey)

        // Streaming delta changes contentKey.
        val convStream = conv1.copy(
            streamTail = AgentStreamTailDto(runId = "run-2", text = "More tokens")
        )
        val keysStream = computeAgentScrollKeys(convStream, null)
        assertNotEquals(keys1.contentKey, keysStream.contentKey)
    }

    @Test
    fun `blank chat autoscrolls as content grows, disengages on scroll up, and resumes at bottom`() {
        val tracker = AgentAutoScrollTracker(
            initialContentKey = 1,
            initialDisclosureKey = 1,
            isInitiallyEmpty = true,
            bottomTolerancePx = 12,
            exactBottomPx = 4,
        )

        // Unmeasured then first short layout (fits in viewport).
        assertFalse(tracker.onSample(value = 0, maxValue = Int.MAX_VALUE, contentKey = 1, disclosureKey = 1, isScrollInProgress = false))
        assertFalse(tracker.onSample(value = 0, maxValue = 0, contentKey = 1, disclosureKey = 1, isScrollInProgress = false))
        assertTrue(tracker.isAtBottom)

        // Stream chunk arrives: composition updates contentKey, then layout grows maxValue to 300.
        assertFalse(tracker.onSample(value = 0, maxValue = 0, contentKey = 2, disclosureKey = 1, isScrollInProgress = false))
        assertTrue(tracker.onSample(value = 0, maxValue = 300, contentKey = 2, disclosureKey = 1, isScrollInProgress = false))
        assertTrue(tracker.isAtBottom)

        // Next chunk grows maxValue 300 -> 520 while at bottom -> autoscrolls.
        assertFalse(tracker.onSample(value = 300, maxValue = 300, contentKey = 3, disclosureKey = 1, isScrollInProgress = false))
        assertTrue(tracker.onSample(value = 300, maxValue = 520, contentKey = 3, disclosureKey = 1, isScrollInProgress = false))

        // User scrolls UP slightly (520 -> 510) -> disengages immediately!
        assertFalse(tracker.onSample(value = 510, maxValue = 520, contentKey = 3, disclosureKey = 1, isScrollInProgress = true))
        assertFalse(tracker.isAtBottom)

        // More streaming arrives while scrolled up -> MUST NOT autoscroll.
        assertFalse(tracker.onSample(value = 510, maxValue = 520, contentKey = 4, disclosureKey = 1, isScrollInProgress = false))
        assertFalse(tracker.onSample(value = 510, maxValue = 700, contentKey = 4, disclosureKey = 1, isScrollInProgress = false))
        assertFalse(tracker.isAtBottom)

        // User scrolls back DOWN to bottom (700) -> re-engages!
        assertFalse(tracker.onSample(value = 700, maxValue = 700, contentKey = 4, disclosureKey = 1, isScrollInProgress = false))
        assertTrue(tracker.isAtBottom)

        // Next stream chunk -> autoscrolls again!
        assertFalse(tracker.onSample(value = 700, maxValue = 700, contentKey = 5, disclosureKey = 1, isScrollInProgress = false))
        assertTrue(tracker.onSample(value = 700, maxValue = 860, contentKey = 5, disclosureKey = 1, isScrollInProgress = false))
    }

    @Test
    fun `populated chat starts unanchored at top and disclosure toggles never yank viewport`() {
        val tracker = AgentAutoScrollTracker(
            initialContentKey = 10,
            initialDisclosureKey = 1,
            isInitiallyEmpty = false,
            bottomTolerancePx = 12,
            exactBottomPx = 4,
        )

        // First layout of an already-long chat at top (value = 0, maxValue = 900) stays at top.
        assertFalse(tracker.onSample(value = 0, maxValue = 900, contentKey = 10, disclosureKey = 1, isScrollInProgress = false))
        assertFalse(tracker.isAtBottom)

        // Scroll to bottom -> anchored.
        assertFalse(tracker.onSample(value = 900, maxValue = 900, contentKey = 10, disclosureKey = 1, isScrollInProgress = false))
        assertTrue(tracker.isAtBottom)

        // User expands a thinking drawer -> disclosureKey changes, then maxValue grows 900 -> 1150 -> MUST NOT scroll!
        assertFalse(tracker.onSample(value = 900, maxValue = 900, contentKey = 10, disclosureKey = 2, isScrollInProgress = false))
        assertFalse(tracker.onSample(value = 900, maxValue = 1150, contentKey = 10, disclosureKey = 2, isScrollInProgress = false))
        assertFalse(tracker.isAtBottom)
    }
}
