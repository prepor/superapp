/**
 * Pure JVM unit tests for Android `RichDocumentBrick` mail layout, WCAG contrast,
 * column classification/stacking, proportional tables, and image/alt sanitization.
 */
package dev.superapp.v2

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class RichDocumentLayoutTest {
    private fun textPara(text: String, align: String = "left") = DocBlockDto.Paragraph(
        align = align,
        spans = listOf(InlineSpanDto.Text(text = text)),
    )

    private fun imgBlock(
        width: Int? = null,
        height: Int? = null,
        isAvatar: Boolean = false,
        alt: String = "",
    ) = DocBlockDto.Image(
        hash = "h1",
        alt = alt,
        width = width,
        height = height,
        isAvatar = isAvatar,
    )

    @Test
    fun ensureContrastHexEnforcesWcagReadableInkAcrossEmailSurfaces() {
        // Dark cards (Google AI Studio #181818, Survival Race #000000, DHL #666666)
        assertEquals(0xF4F4F4L, ensureContrastHex(0x000000L, 0x111111L))
        assertEquals(0xF4F4F4L, ensureContrastHex(0x181818L, 0x222222L))
        assertEquals(0xF4F4F4L, ensureContrastHex(0x666666L, 0x555555L))
        assertTrue(wcagContrast(0x666666L, ensureContrastHex(0x666666L, null)) >= 4.5)

        // Already high-contrast candidate color on dark card is preserved
        assertEquals(0xFFFFFFL, ensureContrastHex(0x181818L, 0xFFFFFFL))

        // White surface rejects light-grey / white text and upgrades to deep Ink
        assertEquals(0x111111L, ensureContrastHex(0xFFFFFFL, 0xFFFFFFL))
        assertEquals(0x111111L, ensureContrastHex(0xFFFFFFL, 0xBDBDBDL))
        // High-contrast brand link blue on white passes WCAG >= 4.5 and is preserved
        assertEquals(0x1A56DBL, ensureContrastHex(0xFFFFFFL, 0x1A56DBL))

        // Mid-luminance & red surfaces where an L<0.22 cutoff previously degraded contrast!
        // Google red (#EA4335), Material red (#E53935), mid-greys (#808080, #777777, #757575)
        for (bg in listOf(0xEA4335L, 0xE53935L, 0x808080L, 0x777777L, 0x767676L, 0x757575L)) {
            val resolved = ensureContrastHex(bg, 0xFFFFFFL)
            val ratio = wcagContrast(bg, resolved)
            assertTrue(
                "bg=#${bg.toString(16)} resolved=#${resolved.toString(16)} must hit WCAG>=4.5 (got $ratio)",
                ratio >= 4.5,
            )
        }
        assertEquals(0x111111L, ensureContrastHex(0xEA4335L, 0xFFFFFFL))
        assertEquals(0x111111L, ensureContrastHex(0x808080L, null))
        assertEquals(0x000000L, ensureContrastHex(0xE53935L, 0xFFFFFFL))
        assertEquals(0x000000L, ensureContrastHex(0x777777L, null))
        assertFalse("#808080 should not be classified as dark surface", isDarkSurface(0x808080L))
        assertFalse("#EA4335 should not be classified as dark surface", isDarkSurface(0xEA4335L))

        // Exhaustive 0..255 greyscale sweep: EVERY surface is mathematically guaranteed >= 4.5:1
        for (v in 0..255) {
            val bg = ((v.toLong() shl 16) or (v.toLong() shl 8) or v.toLong())
            val fg = ensureContrastHex(bg, null)
            assertTrue(
                "grey #$v failed WCAG 4.5:1 (fg=#${fg.toString(16)}, ratio=${wcagContrast(bg, fg)})",
                wcagContrast(bg, fg) >= 4.5,
            )
        }

        // Inline code spans on mid-grey cards (e.g. #767676 with white text) MUST validate
        // foreground ink against their actual code background (#F5F5F5 or #2B2B2B), never white-on-#F5F5F5!
        for (bg in listOf(0x767676L, 0x777777L, 0x808080L, 0x181818L, 0xFFFFFFL)) {
            val codeBg = surfaceCodeBgHex(bg)
            val codeInkExplicit = resolveInlineSpanInkHex(bg, 0xFFFFFFL, 0xFFFFFFL, isCode = true)
            val codeInkInherited = resolveInlineSpanInkHex(bg, 0xFFFFFFL, null, isCode = true)
            assertTrue(
                "explicit code span on #${bg.toString(16)} must hit WCAG>=4.5 against codeBg #${codeBg.toString(16)}",
                wcagContrast(codeBg, codeInkExplicit) >= 4.5,
            )
            assertTrue(
                "inherited code span on #${bg.toString(16)} must hit WCAG>=4.5 against codeBg #${codeBg.toString(16)}",
                wcagContrast(codeBg, codeInkInherited) >= 4.5,
            )
        }

        // Amazon yellow CTA (#FFD916) rejects white text and uses dark Ink
        assertEquals(0x111111L, ensureContrastHex(0xFFD916L, 0xFFFFFFL))
    }

    @Test
    fun classifyColumnsAndStackingMatchRealEmailPatterns() {
        // 1. Link / Revolut 3-column transaction row: [Icon(40), Flexible, CompactRight]
        val txCols = listOf(
            listOf(imgBlock(width = 40, height = 40, isAvatar = true)),
            listOf(textPara("Anthropic"), textPara("Renewed Nov 2")),
            listOf(textPara("€214.20", align = "right")),
        )
        val txKinds = txCols.map { classifyRichColumn(it) }
        assertEquals(RichColKind.Icon(40f), txKinds[0])
        assertEquals(RichColKind.Flexible, txKinds[1])
        assertEquals(RichColKind.CompactRight, txKinds[2])
        assertFalse("3-col transaction row must stay horizontal on Cover 310dp", shouldStackColumns(txKinds, 310f))
        assertTrue("3-col transaction row stacks only under 200dp", shouldStackColumns(txKinds, 180f))

        // 2. Amazon product row: [Thumbnail(122), Flexible]
        val prodKinds = listOf(
            classifyRichColumn(listOf(imgBlock(width = 122, height = 122))),
            classifyRichColumn(listOf(textPara("Wireless Mouse"), textPara("€14.39"))),
        )
        assertEquals(RichColKind.Thumbnail(122f), prodKinds[0])
        assertEquals(RichColKind.Flexible, prodKinds[1])
        assertFalse(shouldStackColumns(prodKinds, 310f))
        // Thumbnail caps to 36% of narrow screen width so title always has ample room
        assertTrue(effectiveThumbWidthDp(122f, 300f) <= 108.1f)

        // 2b. 3-column [Thumbnail(122), Flexible, CompactRight("€1,214.20")] stays horizontal on 310dp Cover
        val prodPriceCols = listOf(
            listOf(imgBlock(width = 122, height = 122)),
            listOf(textPara("Wireless Mouse")),
            listOf(textPara("€1,214.20", align = "right")),
        )
        val prodPriceKinds = prodPriceCols.map { classifyRichColumn(it) }
        val prodPriceCompact = prodPriceCols.mapIndexed { i, c ->
            if (prodPriceKinds[i] is RichColKind.CompactRight) computeCompactRightMaxWidthDp(c, 310f) else 0f
        }
        assertFalse(
            "[Thumb122, Flex, CompactRight(€1,214.20)] should stay horizontal on 310dp Cover",
            shouldStackColumns(prodPriceKinds, 310f, prodPriceCompact),
        )

        // 3. Amazon 4-step tracker bar: 4x StepBadge
        val stepCol = listOf(
            DocBlockDto.Card(maxWidthPx = 19, bg = 0x067D62L, radiusPx = 10),
            textPara("Delivered", align = "center"),
        )
        val stepKinds = List(4) { classifyRichColumn(stepCol) }
        assertTrue(stepKinds.all { it is RichColKind.StepBadge })
        assertFalse("4-step bar stays horizontal on 310dp Cover", shouldStackColumns(stepKinds, 310f))
        assertTrue("4-step bar stacks below 240dp", shouldStackColumns(stepKinds, 220f))

        // 4. Bolt 5 social icons AND 7+ icon social footers use FlowRow (never clip in fixed Row)
        val socialKinds = List(5) { classifyRichColumn(listOf(imgBlock(width = 24, height = 24))) }
        assertFalse(shouldStackColumns(socialKinds, 300f))
        val sevenIcons = List(7) { classifyRichColumn(listOf(imgBlock(width = 32, height = 32))) }
        assertFalse(shouldStackColumns(sevenIcons, 290f))

        // 4b. Single-flex row with multiple long CompactRight columns MUST stack before starving Flexible!
        val crowdedCols = listOf(
            listOf(imgBlock(width = 40, height = 40, isAvatar = true)),
            listOf(textPara("Order Item Title")),
            listOf(textPara("16-char value AA", align = "right")),
            listOf(textPara("16-char value BB", align = "right")),
        )
        val crowdedKinds = crowdedCols.map { classifyRichColumn(it) }
        val crowdedCompactW = crowdedCols.mapIndexed { i, c ->
            if (crowdedKinds[i] is RichColKind.CompactRight) computeCompactRightMaxWidthDp(c, 310f) else 0f
        }
        assertTrue(
            "single-flex row with two wide CompactRight columns on 310dp must stack instead of crushing flex to 0dp",
            shouldStackColumns(crowdedKinds, 310f, crowdedCompactW),
        )
        // Same crowded row fits comfortably on 760dp Fold Fullscreen
        val wideCompactW = crowdedCols.mapIndexed { i, c ->
            if (crowdedKinds[i] is RichColKind.CompactRight) computeCompactRightMaxWidthDp(c, 760f) else 0f
        }
        assertFalse(
            "crowded row should stay horizontal on 760dp Fullscreen",
            shouldStackColumns(crowdedKinds, 760f, wideCompactW),
        )

        // 5. Pure Flexible multi-column newsletters stack based on actual available width
        val twoFlex = listOf(RichColKind.Flexible, RichColKind.Flexible)
        assertTrue("2 flex cols stack on 310dp Cover", shouldStackColumns(twoFlex, 310f))
        assertFalse("2 flex cols sit side-by-side on 360dp+", shouldStackColumns(twoFlex, 360f))

        val threeFlex = listOf(RichColKind.Flexible, RichColKind.Flexible, RichColKind.Flexible)
        assertTrue("3 flex cols stack on 380dp Inner half", shouldStackColumns(threeFlex, 380f))
        assertFalse("3 flex cols sit side-by-side on 700dp Fullscreen", shouldStackColumns(threeFlex, 700f))

        // 6. CompactRight max width stays bounded below half of row width
        val maxW = computeCompactRightMaxWidthDp(listOf(textPara("€14.20", align = "right")), 320f)
        assertTrue("compact right width should fit cleanly: $maxW", maxW in 52f..147.2f)

        // 7. Sentry Top Issues flex row: [CompactLead(50dp), Flexible, CompactRight(Badge)] stays horizontal on Cover 310dp
        val issueCols = listOf(
            listOf(textPara("3.2k")),
            listOf(
                DocBlockDto.Paragraph(align = "left", truncate = true, spans = listOf(InlineSpanDto.Text("Phoenix.ActionClauseError", bold = true))),
                DocBlockDto.Paragraph(align = "left", truncate = true, spans = listOf(InlineSpanDto.Text("no function clause matching..."))),
                textPara("elixir"),
            ),
            listOf(DocBlockDto.Paragraph(align = "right", spans = listOf(InlineSpanDto.Badge("Ongoing", bg = 0xF0F0F2L, color = 0x6A6772L)))),
        )
        val issueKinds = classifyRichColumns(issueCols, 310f)
        assertEquals(RichColKind.CompactLead(50f), issueKinds[0])
        assertEquals(RichColKind.Flexible, issueKinds[1])
        assertEquals(RichColKind.CompactRight, issueKinds[2])
        val issueCompact = issueCols.mapIndexed { i, c ->
            if (issueKinds[i] is RichColKind.CompactRight) computeCompactRightMaxWidthDp(c, 310f) else 0f
        }
        assertFalse(
            "Top Issue row [3.2k | details | Ongoing] stays horizontal on 310dp Cover",
            shouldStackColumns(issueKinds, 310f, issueCompact),
        )

        // 8. Heading + right-aligned swatched legend row stacks on narrow Cover (310dp) and sits on one row on 600dp
        val breakdownCols = listOf(
            listOf(DocBlockDto.Heading(level = 4, align = "left", spans = listOf(InlineSpanDto.Text("Issues Breakdown")))),
            listOf(
                DocBlockDto.Paragraph(
                    align = "right",
                    spans = listOf(
                        InlineSpanDto.Swatch(0xEDCA60L),
                        InlineSpanDto.Text("New (19) "),
                        InlineSpanDto.Swatch(0xDAD9DEL),
                        InlineSpanDto.Text("Ongoing (45)"),
                    ),
                ),
            ),
        )
        val breakdownKindsCover = classifyRichColumns(breakdownCols, 310f)
        assertTrue(breakdownKindsCover[0] is RichColKind.CompactLead)
        assertTrue("heading + legend stacks on 310dp Cover", shouldStackColumns(breakdownKindsCover, 310f))
        val breakdownKindsWide = classifyRichColumns(breakdownCols, 600f)
        assertFalse("heading + legend sits side-by-side on 600dp", shouldStackColumns(breakdownKindsWide, 600f))
    }

    @Test
    fun tableLayoutUsesProportionalWidthsAndHorizontalScrollWhenWide() {
        // 1. Compact 2-column key/value table fits without scrolling and gives longer column more width
        val compact = computeTableColumnWidthsDp(
            headers = listOf(
                listOf(InlineSpanDto.Text("Qty")),
                listOf(InlineSpanDto.Text("Item Description")),
            ),
            rows = listOf(
                listOf(
                    listOf(InlineSpanDto.Text("1")),
                    listOf(InlineSpanDto.Text("USB-C Docking Station Pro")),
                ),
            ),
            availWidthDp = 340f,
        )
        assertFalse(compact.needsHorizontalScroll)
        assertEquals(2, compact.colCount)
        assertEquals(340f, compact.colWidthsDp.sum(), 0.5f)
        assertTrue(
            "Description col must be significantly wider than Qty col: ${compact.colWidthsDp}",
            compact.colWidthsDp[1] > compact.colWidthsDp[0] * 1.6f,
        )

        // 2. Wide 4-column PayPal/GitHub table enables horizontal scroll instead of crushing cells
        val wide = computeTableColumnWidthsDp(
            headers = listOf(
                listOf(InlineSpanDto.Text("Description")),
                listOf(InlineSpanDto.Text("Unit price")),
                listOf(InlineSpanDto.Text("Qty")),
                listOf(InlineSpanDto.Text("Amount")),
            ),
            rows = listOf(
                listOf(
                    listOf(InlineSpanDto.Text("Annual Cloud Infrastructure Plan")),
                    listOf(InlineSpanDto.Text("€199.00")),
                    listOf(InlineSpanDto.Text("1")),
                    listOf(InlineSpanDto.Text("€199.00")),
                ),
                // Ragged row with fewer cells still normalizes to 4 columns
                listOf(listOf(InlineSpanDto.Text("Subtotal"))),
            ),
            availWidthDp = 310f,
        )
        assertTrue("4-col receipt table on 310dp must scroll horizontally", wide.needsHorizontalScroll)
        assertEquals(4, wide.colCount)
        assertTrue(wide.colWidthsDp.all { it >= 56f })

        // 3. Swatch-leading summary table keeps the swatch column compact at 28dp (no flex bloat!)
        val swatched = computeTableColumnWidthsDp(
            headers = listOf(
                emptyList(),
                listOf(InlineSpanDto.Text("Project name")),
                listOf(InlineSpanDto.Text("Errors")),
                listOf(InlineSpanDto.Text("New\nIssues")),
            ),
            rows = listOf(
                listOf(
                    listOf(InlineSpanDto.Swatch(0x7553FFL)),
                    listOf(InlineSpanDto.Text("elixir")),
                    listOf(InlineSpanDto.Text("5.7k")),
                    listOf(InlineSpanDto.Text("19")),
                ),
            ),
            availWidthDp = 420f,
        )
        assertFalse(swatched.needsHorizontalScroll)
        assertEquals(28f, swatched.colWidthsDp[0], 0.01f)
        assertEquals(420f, swatched.colWidthsDp.sum(), 0.5f)
    }

    @Test
    fun tinyBadgeImagesUnattributedAvatarsInlineImagesAndAltSanitization() {
        // 19dp step badge image must NOT blow up to 32dp!
        val badge = computeImageDisplaySize(
            intrinsicWidthPx = 38,
            intrinsicHeightPx = 38,
            attrWidth = 19,
            attrHeight = 19,
            maxWidthDp = 19f,
            maxHeightDp = 19f,
        )
        assertEquals(19f, badge.widthDp, 0.01f)
        assertEquals(19f, badge.heightDp, 0.01f)

        // Avatar with no HTML width/height attributes caps to <= 56dp (never blows up to 320dp!)
        val avatar = computeImageDisplaySize(
            intrinsicWidthPx = 400,
            intrinsicHeightPx = 400,
            attrWidth = null,
            attrHeight = null,
            maxWidthDp = 360f,
            maxHeightDp = 320f,
            isAvatar = true,
        )
        assertEquals(56f, avatar.widthDp, 0.01f)
        assertEquals(56f, avatar.heightDp, 0.01f)

        // InlineImage preserves aspect ratio (e.g. 120x30 brand badge -> 120x30, 300x100 -> 132x44)
        val inlineWide = computeInlineImageSizeDp(width = 300, height = 100)
        assertEquals(132f, inlineWide.widthDp, 0.01f)
        assertEquals(44f, inlineWide.heightDp, 0.01f)
        val inlineZero = computeInlineImageSizeDp(width = 0, height = 0)
        assertEquals(18f, inlineZero.widthDp, 0.01f)
        assertEquals(18f, inlineZero.heightDp, 0.01f)

        // DHL alt text containing literal `<br>` tags is sanitized cleanly
        assertEquals("Ablageort buchen", sanitizeImageAlt("Ablageort<br>buchen"))
        assertEquals("Paket umleiten", sanitizeImageAlt("Paket<BR />  umleiten"))
    }

    @Test
    fun codeCopyButtonPaletteHitsWcagOnLightAndDarkSurfaces() {
        for (surface in listOf(0xFFFFFFL, 0xF5F5F5L, 0x808080L, 0x181818L, 0x000000L)) {
            for (copied in listOf(false, true)) {
                val p = codeCopyButtonPalette(surface, copied)
                val ratio = wcagContrast(p.bgHex, p.inkHex)
                assertTrue(
                    "surface=#${surface.toString(16)} copied=$copied must hit WCAG>=4.5 (got $ratio)",
                    ratio >= 4.5,
                )
            }
            val idle = codeCopyButtonPalette(surface, copied = false)
            val done = codeCopyButtonPalette(surface, copied = true)
            assertTrue(
                "copied state must visually invert button background on surface=#${surface.toString(16)}",
                idle.bgHex != done.bgHex && idle.inkHex != done.inkHex,
            )
        }
    }

    @Test
    fun copiedCodeBlockTrackerSingleSlotStreamingResetAndTimerGen() {
        val tracker = CopiedCodeBlockTracker()
        assertEquals(null, tracker.current)

        val g1 = tracker.markCopied("p1-t1-b0", "SELECT 1;")
        assertTrue(tracker.current?.matches("p1-t1-b0", "SELECT 1;") == true)
        assertFalse(tracker.current?.matches("p1-t1-b1", "SELECT 1;") == true)
        // Streaming additional tokens into the same block resets copied match immediately.
        assertFalse(tracker.current?.matches("p1-t1-b0", "SELECT 1;\nSELECT 2;") == true)

        // Copying block B immediately reverts block A (single active badge parity with desktop).
        val g2 = tracker.markCopied("p1-t1-b1", "git status -sb")
        assertTrue(g2 > g1)
        assertFalse(tracker.current?.matches("p1-t1-b0", "SELECT 1;") == true)
        assertTrue(tracker.current?.matches("p1-t1-b1", "git status -sb") == true)

        // Stale timer callback from block A must not clear block B.
        assertFalse(tracker.clearIfGenMatches(g1))
        assertTrue(tracker.current?.matches("p1-t1-b1", "git status -sb") == true)

        // Matching timer callback clears cleanly.
        assertTrue(tracker.clearIfGenMatches(g2))
        assertEquals(null, tracker.current)

        // Wire command serializes to the exact JNI CopyText contract.
        val wire = SnapshotCodec.encodeCommand(CoreCommand.CopyText("echo ok"))
        assertEquals("""{"type":"copyText","text":"echo ok"}""", wire)
    }
}
