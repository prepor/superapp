/**
 * Strict Rust <-> Kotlin contract tests and pure layout/scroll math verification:
 * - Decodes Rust-generated `golden_snapshots.json` with `ignoreUnknownKeys = false` so ANY
 *   DTO drift between `crates/android-jni/src/dto.rs` and `CoreBridge.kt` fails immediately.
 * - Verifies minimal-scroll cursor math (`computeMinimalScrollTarget`) and aspect-preserving
 *   non-upscaling image display sizing (`computeImageDisplaySize`).
 * - Verifies `CoreCommand` wire serialization including logical-clock `Tick`.
 */
package dev.superapp.v2

import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SuperappContractTest {
    private fun stripRustSkippedNulls(
        el: JsonElement,
        isSnapshotRoot: Boolean = false,
        inPendingEffects: Boolean = false,
    ): JsonElement =
        when (el) {
            is JsonObject -> JsonObject(
                el.entries
                    .filterNot { (k, v) ->
                        v is JsonNull && (
                            (isSnapshotRoot && (k == "lastError" || k == "nextTimerDelayMs")) ||
                                (inPendingEffects && k == "extra")
                            )
                    }
                    .associate { (k, v) ->
                        k to stripRustSkippedNulls(
                            v,
                            isSnapshotRoot = false,
                            inPendingEffects = isSnapshotRoot && k == "pendingEffects",
                        )
                    },
            )
            is JsonArray -> JsonArray(
                el.map { stripRustSkippedNulls(it, isSnapshotRoot = false, inPendingEffects = inPendingEffects) },
            )
            else -> el
        }

    @Test
    fun goldenSnapshotsDecodeStrictlyAndRoundtripWithZeroFieldDrift() {
        val stream = javaClass.classLoader?.getResourceAsStream("golden_snapshots.json")
        assertNotNull("golden_snapshots.json test resource must exist", stream)
        val raw = stream!!.bufferedReader().use { it.readText() }
        val suite = SnapshotCodec.decodeGoldenSuiteStrict(raw)

        val expectedKeys = setOf(
            "initial",
            "mail_filtered",
            "mail_thread_rich_images",
            "mail_draft_form",
            "overlay_launcher",
            "overview_open",
            "agent_chat",
            "custom_panel",
            "notes_editor",
            "terminal_desktop_only",
            "calendar_grid",
            "calendar_month",
            "calendar_agenda",
            "calendar_draft",
            "calendar_availability",
            "rss_article_media",
            "files_browser",
        )
        assertEquals(expectedKeys, suite.keys)

        // Re-encode roundtrip check: catches ANY field removed on Rust side that still had a Kotlin default!
        val rawRoot = SnapshotCodec.parseJsonElement(raw) as JsonObject
        val reencodedRoot = SnapshotCodec.encodeGoldenSuiteStrict(suite) as JsonObject
        for (key in expectedKeys) {
            val expectedSnapJson = rawRoot.getValue(key)
            val actualSnapJson = stripRustSkippedNulls(reencodedRoot.getValue(key), isSnapshotRoot = true)
            assertEquals(
                "Kotlin re-encoded DTO drifted from Rust golden for '$key'",
                expectedSnapJson,
                actualSnapJson,
            )
        }

        // Verify all 25 polymorphic DTO variants decoded cleanly across the golden suite
        val allBricks = suite.values.flatMap { it.panels.values }.flatMap { it.bricks }
        assertTrue(allBricks.any { it is BrickDto.Header })
        assertTrue(allBricks.any { it is BrickDto.ListView })
        assertTrue(allBricks.any { it is BrickDto.Meta })
        assertTrue(allBricks.any { it is BrickDto.Text })
        assertTrue(allBricks.any { it is BrickDto.Feed })
        assertTrue(allBricks.any { it is BrickDto.Editor })
        assertTrue(allBricks.any { it is BrickDto.RichDocument })
        assertTrue(allBricks.any { it is BrickDto.Form })
        assertTrue(allBricks.any { it is BrickDto.Conversation })
        assertTrue(allBricks.any { it is BrickDto.Composer })
        assertTrue(allBricks.any { it is BrickDto.Custom })
        assertTrue(allBricks.any { it is BrickDto.Terminal })

        val termSnap = suite.getValue("terminal_desktop_only")
        val termBricks = termSnap.panels.values.flatMap { it.bricks }.filterIsInstance<BrickDto.Terminal>()
        assertTrue("terminal_desktop_only golden must contain BrickDto.Terminal", termBricks.isNotEmpty())
        assertTrue("Android BrickDto.Terminal must have desktopSupported=false", termBricks.all { !it.desktopSupported })
        assertTrue(allBricks.any { it is BrickDto.TimeGrid })
        assertTrue(allBricks.any { it is BrickDto.MonthGrid })
        assertTrue(allBricks.any { it is BrickDto.TimeTracks })
        assertTrue(allBricks.any { it is BrickDto.PathBar })
        assertTrue(allBricks.any { it is BrickDto.FileViewer })
        assertTrue(allBricks.any { it is BrickDto.PanelApprovals })

        val customKinds = mutableSetOf<String>()
        fun collectCustomKinds(n: CustomUiNodeDto) {
            customKinds.add(n.kind::class.simpleName ?: "")
            for (c in n.children) collectCustomKinds(c)
        }
        for (cb in allBricks.filterIsInstance<BrickDto.Custom>()) {
            collectCustomKinds(cb.node)
        }
        assertEquals(
            "all 18 CustomNodeKindDto variants must decode strictly from golden_snapshots.json",
            18,
            customKinds.size,
        )

        val formFields = allBricks.filterIsInstance<BrickDto.Form>().flatMap { it.fields }
        assertTrue(formFields.any { it is FormFieldDto.Select })
        assertTrue(formFields.any { it is FormFieldDto.TextLine })
        assertTrue(formFields.any { it is FormFieldDto.AttachmentList })
        assertTrue(formFields.any { it is FormFieldDto.Toggle })

        val threadSnap = suite.getValue("mail_thread_rich_images")
        val richDocs = threadSnap.panels.values
            .flatMap { it.bricks }
            .flatMap { brick ->
                when (brick) {
                    is BrickDto.RichDocument -> listOf(brick.doc)
                    is BrickDto.Feed -> brick.entries.mapNotNull { it.richBody }
                    else -> emptyList()
                }
            }
        assertTrue("expected RichDoc in mail_thread_rich_images", richDocs.isNotEmpty())
        val blocks = richDocs.flatMap { it.blocks }
        assertTrue(blocks.any { it is DocBlockDto.Paragraph })
        assertTrue(blocks.any { it is DocBlockDto.Heading })
        assertTrue(blocks.any { it is DocBlockDto.Quote })
        assertTrue(blocks.any { it is DocBlockDto.ListBlock })
        assertTrue(blocks.any { it is DocBlockDto.CodeBlock })
        assertTrue(blocks.any { it is DocBlockDto.Rule })
        assertTrue(blocks.any { it is DocBlockDto.Image })
        assertTrue(blocks.any { it is DocBlockDto.Table })
        assertTrue(blocks.any { it is DocBlockDto.Card })
        assertTrue(blocks.any { it is DocBlockDto.Columns })
        assertTrue(blocks.any { it is DocBlockDto.BarChart })
        assertTrue(blocks.any { it is DocBlockDto.SegmentedBar })
        val allParaSpans = blocks.filterIsInstance<DocBlockDto.Paragraph>().flatMap { it.spans }
        assertTrue(allParaSpans.any { it is InlineSpanDto.Swatch })
        assertTrue(allParaSpans.any { it is InlineSpanDto.Badge })

        val imageBlocks = blocks.filterIsInstance<DocBlockDto.Image>()
        assertTrue(imageBlocks.any { it.hash == "h-ready" && it.localPath != null && !it.failed })
        assertTrue(imageBlocks.any { it.hash == "h-loading" && it.localPath == null && !it.failed })
        assertTrue(imageBlocks.any { it.hash == "h-failed" && it.localPath == null && it.failed })

        val tableInlineImgs = blocks
            .filterIsInstance<DocBlockDto.Table>()
            .flatMap { it.rows }
            .flatten()
            .flatten()
            .filterIsInstance<InlineSpanDto.InlineImage>()
        assertTrue(tableInlineImgs.any { it.hash == "h-cell" && it.localPath != null })

        // Verify overlays & overview
        assertEquals("Launcher", suite.getValue("overlay_launcher").overlay)
        assertTrue(suite.getValue("overview_open").overviewOpen)

        // Verify agent_chat assistant Markdown `richBody` decodes natively
        val agentSnap = suite.getValue("agent_chat")
        val convBricks = agentSnap.panels.values
            .flatMap { it.bricks }
            .filterIsInstance<BrickDto.Conversation>()
        assertTrue("expected Conversation brick in agent_chat golden", convBricks.isNotEmpty())

        // Verify notes_editor borderless Markdown Document + UTF-16 styleSpans decode cleanly
        val notesSnap = suite.getValue("notes_editor")
        val noteEditors = notesSnap.panels.values
            .flatMap { it.bricks }
            .filterIsInstance<BrickDto.Editor>()
        assertTrue("expected Editor brick in notes_editor golden", noteEditors.isNotEmpty())
        val docEditor = noteEditors.first { it.presentation == "document" }
        assertEquals("markdown", docEditor.syntax)
        assertTrue("expected non-empty Markdown styleSpans", docEditor.styleSpans.isNotEmpty())
        assertTrue(docEditor.styleSpans.all { it.start in 0..docEditor.content.length && it.end in it.start..docEditor.content.length })
        val styled = buildMarkdownSourceAnnotatedString(docEditor.content, docEditor.styleSpans)
        assertEquals(docEditor.content, styled.text)
        assertTrue("expected styled SpanStyles in AnnotatedString", styled.spanStyles.isNotEmpty())
        // Stale/out-of-range spans during fast IME typing must clamp cleanly without throwing
        val clamped = buildMarkdownSourceAnnotatedString("Hi", docEditor.styleSpans)
        assertEquals("Hi", clamped.text)
        val asstRich = convBricks.flatMap { it.conversation.turns }.firstOrNull { !it.isUser }?.richBody
        assertNotNull("assistant Markdown turn must decode richBody", asstRich)
        assertTrue(asstRich!!.blocks.any { it is DocBlockDto.Heading })
        assertTrue(asstRich.blocks.any { it is DocBlockDto.ListBlock })

        // Verify rss_article_media golden decodes DocBlockDto.Media cleanly
        val rssSnap = suite.getValue("rss_article_media")
        val mediaBlocks = rssSnap.panels.values
            .flatMap { it.bricks }
            .filterIsInstance<BrickDto.RichDocument>()
            .flatMap { it.doc.blocks }
            .filterIsInstance<DocBlockDto.Media>()
        assertTrue("expected DocBlockDto.Media in rss_article_media", mediaBlocks.isNotEmpty())
        val firstMedia = mediaBlocks.first()
        assertEquals("video", firstMedia.kind)
        assertEquals(480, firstMedia.width)
        assertEquals(270, firstMedia.height)
        assertEquals("https://example.com/workshop/media/hover.mp4", firstMedia.srcUrl)
    }

    @Test
    fun androidMediaSlotPolicyEnforcesLruCapThreeSingleLockAndResumePosition() {
        val policy = MediaSlotPolicy(maxSlots = 3)
        val k0 = MediaKey(1L, "clip-0")
        val k1 = MediaKey(1L, "clip-1")
        val k2 = MediaKey(1L, "clip-2")
        val k3 = MediaKey(1L, "clip-3")

        assertTrue(policy.touch(k0, MediaPlaybackStatus.Playing, interactive = true, positionMs = 0L).evicted.isEmpty())
        policy.updatePosition(k0, 9_500L)
        assertEquals(listOf(k0), policy.pauseOthers(k1))
        assertTrue(policy.touch(k1, MediaPlaybackStatus.Playing, interactive = true, positionMs = 0L).evicted.isEmpty())
        assertEquals(listOf(k1), policy.pauseOthers(k2))
        assertTrue(policy.touch(k2, MediaPlaybackStatus.Playing, interactive = true, positionMs = 0L).evicted.isEmpty())
        assertEquals(listOf(k2), policy.pauseOthers(k3))

        // 4th clip must LRU-evict clip-0 while preserving its 9_500ms resume position!
        val outcome = policy.touch(k3, MediaPlaybackStatus.Playing, interactive = true, positionMs = 0L)
        assertTrue(outcome.admitted)
        assertEquals(listOf(k0), outcome.evicted)
        assertEquals(3, policy.slots.size)
        assertEquals(9_500L, policy.savedPositions[k0])
        assertEquals(MediaPlaybackStatus.Playing, policy.slots[k3]?.status)
        assertEquals(MediaPlaybackStatus.Paused, policy.slots[k2]?.status)
    }

    @Test
    fun minimalScrollTargetNeverJumpsDownwardStepToTop() {
        // Already fully visible -> no scroll
        assertNull(
            computeMinimalScrollTarget(
                cursorIndex = 5,
                firstVisibleIndex = 2,
                lastVisibleIndex = 10,
                fullyVisibleIndices = (3..9).toSet(),
                viewportItemCount = 7,
            ),
        )
        // Stepped 1 row below last visible (11) with 7 fully visible rows -> scroll minimally to 5
        assertEquals(
            5,
            computeMinimalScrollTarget(
                cursorIndex = 11,
                firstVisibleIndex = 2,
                lastVisibleIndex = 10,
                fullyVisibleIndices = (3..9).toSet(),
                viewportItemCount = 7,
            ),
        )
        // Stepped above first visible (1) -> bring cursor directly to top (1)
        assertEquals(
            1,
            computeMinimalScrollTarget(
                cursorIndex = 1,
                firstVisibleIndex = 2,
                lastVisibleIndex = 10,
                fullyVisibleIndices = (3..9).toSet(),
                viewportItemCount = 7,
            ),
        )
        // Negative / empty guards
        assertNull(computeMinimalScrollTarget(-1, 0, 5, (0..5).toSet(), 6))
        assertNull(computeMinimalScrollTarget(3, 0, 0, emptySet(), 0))
    }

    @Test
    fun imageDisplaySizePreservesAspectAndNeverUpscalesSmallIcons() {
        // Small 48x48 logo stays 48x48 (NOT stretched to 400dp wide!)
        val small = computeImageDisplaySize(
            intrinsicWidthPx = 48,
            intrinsicHeightPx = 48,
            attrWidth = 48,
            attrHeight = 48,
            maxWidthDp = 400f,
            maxHeightDp = 320f,
        )
        assertEquals(48f, small.widthDp, 0.01f)
        assertEquals(48f, small.heightDp, 0.01f)

        // Wide 1600x400 banner scales down cleanly to 400x100 (preserving 4:1 ratio)
        val wide = computeImageDisplaySize(
            intrinsicWidthPx = 1600,
            intrinsicHeightPx = 400,
            attrWidth = null,
            attrHeight = null,
            maxWidthDp = 400f,
            maxHeightDp = 320f,
        )
        assertEquals(400f, wide.widthDp, 0.01f)
        assertEquals(100f, wide.heightDp, 0.01f)

        // Tall 800x3200 image clamps to 320dp height -> 80x320
        val tall = computeImageDisplaySize(
            intrinsicWidthPx = 800,
            intrinsicHeightPx = 3200,
            attrWidth = null,
            attrHeight = null,
            maxWidthDp = 400f,
            maxHeightDp = 320f,
        )
        assertEquals(80f, tall.widthDp, 0.01f)
        assertEquals(320f, tall.heightDp, 0.01f)

        // Single-axis width attribute on 800x400 image preserves 2:1 aspect ratio (no letterboxing!)
        val widthOnly = computeImageDisplaySize(
            intrinsicWidthPx = 800,
            intrinsicHeightPx = 400,
            attrWidth = 200,
            attrHeight = null,
            maxWidthDp = 400f,
            maxHeightDp = 320f,
        )
        assertEquals(200f, widthOnly.widthDp, 0.01f)
        assertEquals(100f, widthOnly.heightDp, 0.01f)

        // Single-axis height attribute on 800x400 image preserves 2:1 aspect ratio
        val heightOnly = computeImageDisplaySize(
            intrinsicWidthPx = 800,
            intrinsicHeightPx = 400,
            attrWidth = null,
            attrHeight = 120,
            maxWidthDp = 400f,
            maxHeightDp = 320f,
        )
        assertEquals(240f, heightOnly.widthDp, 0.01f)
        assertEquals(120f, heightOnly.heightDp, 0.01f)
    }

    @Test
    fun coreCommandsSerializeToExpectedWireJson() {
        val tickProd = SnapshotCodec.encodeCommand(CoreCommand.Tick(nowMs = null, windowActive = true))
        assertTrue(tickProd.contains("\"type\":\"tick\""))
        assertTrue(tickProd.contains("\"windowActive\":true"))

        val tickTest = SnapshotCodec.encodeCommand(CoreCommand.Tick(nowMs = 1700L, windowActive = false))
        assertTrue(tickTest.contains("\"type\":\"tick\""))
        assertTrue(tickTest.contains("\"nowMs\":1700"))
        assertTrue(tickTest.contains("\"windowActive\":false"))

        val focus = SnapshotCodec.encodeCommand(CoreCommand.SetWindowActive(active = false))
        assertEquals("""{"type":"setWindowActive","active":false}""", focus)

        val tap = SnapshotCodec.encodeCommand(CoreCommand.TapListRow(panelId = 42L, rowKey = "t1", openFocused = true))
        assertTrue(tap.contains("\"type\":\"tapListRow\""))
        assertTrue(tap.contains("\"panelId\":42"))
        assertTrue(tap.contains("\"rowKey\":\"t1\""))
        assertTrue(tap.contains("\"openFocused\":true"))

        val tapCustom = SnapshotCodec.encodeCommand(
            CoreCommand.TapListRow(
                panelId = 42L,
                rowKey = "b2",
                openFocused = true,
                listId = "second",
                generation = 7L,
            ),
        )
        assertTrue(tapCustom.contains("\"listId\":\"second\""))
        assertTrue(tapCustom.contains("\"generation\":7"))

        val cpEv = SnapshotCodec.encodeCommand(
            CoreCommand.CustomPanelEvent(panelId = 55L, generation = 4L, callbackId = 9L, payloadJson = "{}"),
        )
        assertTrue(cpEv.contains("\"type\":\"customPanelEvent\""))
        assertTrue(cpEv.contains("\"generation\":4"))
        assertTrue(cpEv.contains("\"callbackId\":9"))

        val paste = SnapshotCodec.encodeCommand(
            CoreCommand.PastePanelContext(panelId = 9L, text = "superapp-panel: mail.thread \"t1\"", appendIfNotContext = false),
        )
        assertTrue(paste.contains("\"type\":\"pastePanelContext\""))
        assertTrue(paste.contains("\"appendIfNotContext\":false"))

        val fsPanel = SnapshotCodec.encodeCommand(CoreCommand.TogglePanelFullscreen(panelId = 17L))
        assertEquals("""{"type":"togglePanelFullscreen","panelId":17}""", fsPanel)

        val copyCtx = SnapshotCodec.encodeCommand(CoreCommand.CopyPanelContext(panelId = 23L))
        assertEquals("""{"type":"copyPanelContext","panelId":23}""", copyCtx)
    }

    @Test
    fun extractInsertedSubstringDetectsMidSentencePanelContextPaste() {
        val prev = "Please explain "
        val pasted = "superapp-panel: mail.thread \"thr-1\"\n# Thread"
        val next = prev + pasted
        assertEquals(pasted, extractInsertedSubstring(prev, next))
        assertTrue(isValidPanelContextHeader(pasted))

        // Mid-string paste between prefix and suffix
        assertEquals(
            pasted,
            extractInsertedSubstring("Before  after", "Before " + pasted + " after"),
        )
        // Replacement SHORTER than previously selected draft text still extracts pasted header!
        val longSelected = "This is a much longer selected paragraph that the user is replacing completely right now"
        val shortHeader = "superapp-panel: sql.tables \"local\""
        assertEquals(shortHeader, extractInsertedSubstring(longSelected, shortHeader))
        assertTrue(isValidPanelContextHeader(shortHeader))

        // Invalid prose / malformed headers starting with `superapp-panel:` are NOT intercepted (zero data loss!)
        assertTrue(!isValidPanelContextHeader("superapp-panel: this is not a valid header"))
        assertTrue(!isValidPanelContextHeader("superapp-panel: mail.thread \"unterminated"))
        assertTrue(!isValidPanelContextHeader("superapp-panel: mail.thread\"abc\""))
        assertTrue(!isValidPanelContextHeader("superapp-panel: mail.thread \"\\q\""))
        assertTrue(!isValidPanelContextHeader("superapp-panel: mail.thread \"t1\"\rgarbage"))
        assertTrue(!isValidPanelContextHeader("superapp-panel:bad.kind \"x\""))
        assertTrue(isValidPanelContextHeader("superapp-panel: mail.thread \"escaped \\\"quote\\\" \\u0041\""))
        // Pure deletion returns empty string
        assertEquals("", extractInsertedSubstring("hello world", "hello"))
    }

    @Test
    fun syncKeystoreExceptionClassifierAndSensitiveClipboardGuardWork() {
        // AEADBadTagException / UnrecoverableKeyException MUST map to KEY_INVALIDATED
        assertTrue(
            classifyKeystoreReadException(javax.crypto.AEADBadTagException("bad tag"))
                .startsWith("KEY_INVALIDATED:"),
        )
        assertTrue(
            classifyKeystoreReadException(java.security.UnrecoverableKeyException("missing"))
                .startsWith("KEY_INVALIDATED:"),
        )
        // Generic I/O / runtime errors map to ERROR (not KEY_INVALIDATED)
        assertTrue(
            classifyKeystoreReadException(IllegalStateException("io fail"))
                .startsWith("ERROR:"),
        )

        // Conditional sensitive clipboard auto-clear only clears when SHA-256 still matches!
        val token = "superapp-sync-v1:fake-pairing-token-for-sha-test"
        val expectedSha = sha256HexUtf8(token)
        assertTrue(shouldClearSensitiveClipboard(token, expectedSha))
        assertTrue(!shouldClearSensitiveClipboard("user copied something else", expectedSha))
        assertTrue(!shouldClearSensitiveClipboard(null, expectedSha))
        assertTrue(!shouldClearSensitiveClipboard("", expectedSha))

        // UUIDv7 String IDs serialize cleanly in agent approval commands
        val resolveJson = SnapshotCodec.encodeCommand(
            CoreCommand.ResolveAgentApproval(
                chatId = "0194b8c0-0000-7000-8000-000000000007",
                runId = "0194b8c0-0001-7000-8000-000000000001",
                callId = "0194b8c0-0002-7000-8000-000000000003",
                allow = false,
            ),
        )
        assertTrue(resolveJson.contains("\"chatId\":\"0194b8c0-0000-7000-8000-000000000007\""))
        assertTrue(resolveJson.contains("\"allow\":false"))
    }

    @Test
    fun gmailOAuthLaunchEffectRoutingDistinguishesOAuthFromPlainLinks() {
        assertTrue(isGmailOAuthLaunchEffect("openUrl", "Gmail OAuth"))
        assertTrue(!isGmailOAuthLaunchEffect("openUrl", "Open URL"))
        assertTrue(!isGmailOAuthLaunchEffect("oauthFinished", "Gmail OAuth"))
        assertTrue(!isGmailOAuthLaunchEffect("openFile", "Gmail OAuth"))
    }

    @Test
    fun markdownSourceVisualTransformationExpandsTabsAndProjectsSpansSafely() {
        val raw = "\tab\tc\n12\t**hi**"
        val boldStart = raw.indexOf("**hi**")
        val spans = listOf(
            SourceStyleSpanDto(start = boldStart, end = boldStart + 6, bold = true, italic = false, dim = false),
        )
        val transformed = buildMarkdownSourceTransformedText(raw, spans)
        assertEquals("    ab  c\n12  **hi**", transformed.text.text)
        // Bidirectional OffsetMapping matches 4-column tab stops and never goes out of bounds
        assertEquals(0, transformed.offsetMapping.originalToTransformed(0))
        assertEquals(4, transformed.offsetMapping.originalToTransformed(1))
        assertEquals(6, transformed.offsetMapping.originalToTransformed(3))
        assertEquals(8, transformed.offsetMapping.originalToTransformed(4))
        assertEquals(0, transformed.offsetMapping.transformedToOriginal(0))
        assertEquals(1, transformed.offsetMapping.transformedToOriginal(4))
        assertEquals(4, transformed.offsetMapping.transformedToOriginal(8))
        assertEquals(raw.length, transformed.offsetMapping.transformedToOriginal(transformed.text.length))
        // Style span shifted cleanly past the tab expansion on line 2
        assertEquals(1, transformed.text.spanStyles.size)
        val projectedBoldStart = transformed.text.text.indexOf("**hi**")
        assertEquals(projectedBoldStart, transformed.text.spanStyles[0].start)
        assertEquals(projectedBoldStart + 6, transformed.text.spanStyles[0].end)

        // EditPanelText serializes optional UTF-16 caret offsets cleanly
        val editJson = SnapshotCodec.encodeCommand(
            CoreCommand.EditPanelText(
                panelId = 7L,
                text = "hello",
                selectionStart = 5,
                selectionEnd = 5,
                beforeSelectionStart = 0,
                beforeSelectionEnd = 0,
            ),
        )
        assertTrue(editJson.contains("\"selectionStart\":5"))
        assertTrue(editJson.contains("\"beforeSelectionStart\":0"))
    }

    @Test
    fun androidMediaSlotPolicyEnforcesLru3InteractiveLockAndPreparedGate() {
        val policy = MediaSlotPolicy(maxSlots = 3)
        val loopKey = MediaKey(1L, "gif-loop")
        val audio1 = MediaKey(1L, "pod-1")
        val audio2 = MediaKey(1L, "pod-2")
        val audio3 = MediaKey(1L, "pod-3")
        val loop2 = MediaKey(1L, "gif-loop-2")

        // 1. Silent autoplay loop starts; interactive playback lock MUST NOT pause it!
        assertTrue(policy.touch(loopKey, MediaPlaybackStatus.Playing, interactive = false, positionMs = 100L).admitted)
        assertTrue(policy.touch(audio1, MediaPlaybackStatus.Playing, interactive = true, positionMs = 5000L).admitted)
        val pausedForAudio1 = policy.pauseOthers(audio1)
        assertTrue("interactive playback must NOT pause silent autoplay loop", loopKey !in pausedForAudio1)
        assertEquals(MediaPlaybackStatus.Playing, policy.slots[loopKey]?.status)

        // 2. Second interactive clip DOES pause first interactive clip (still leaving silent loop Playing!)
        assertTrue(policy.touch(audio2, MediaPlaybackStatus.Playing, interactive = true, positionMs = 1200L).admitted)
        val pausedForAudio2 = policy.pauseOthers(audio2)
        assertEquals(listOf(audio1), pausedForAudio2)
        assertEquals(MediaPlaybackStatus.Paused, policy.slots[audio1]?.status)
        assertEquals(MediaPlaybackStatus.Playing, policy.slots[loopKey]?.status)

        // 3. All 3 slots occupied (1 Playing silent loop + 1 Paused interactive + 1 Playing interactive):
        //    A 4th silent autoplay MUST be rejected (never evicting interactive or Playing slots)!
        assertTrue(!policy.canAdmit(loop2, interactive = false))
        val denied = policy.touch(loop2, MediaPlaybackStatus.Loading, interactive = false)
        assertTrue(!denied.admitted)
        assertEquals(3, policy.slots.size)

        // 4. Interactive 4th clip CAN evict oldest paused interactive slot while preserving resumeAtMs!
        val evictedOutcome = policy.touch(audio3, MediaPlaybackStatus.Playing, interactive = true, positionMs = 0L)
        assertTrue(evictedOutcome.admitted)
        assertEquals(listOf(audio1), evictedOutcome.evicted)
        assertEquals(5000L, policy.savedPositions[audio1])

        // 5. Prepared playback gate MUST block start after Activity.onPause or during Overview!
        assertTrue(shouldStartPreparedMedia(slotMatches = true, wantPlay = true, isForeground = true, isOverviewOpen = false))
        assertTrue(!shouldStartPreparedMedia(slotMatches = true, wantPlay = true, isForeground = false, isOverviewOpen = false))
        assertTrue(!shouldStartPreparedMedia(slotMatches = true, wantPlay = true, isForeground = true, isOverviewOpen = true))
        assertTrue(!shouldStartPreparedMedia(slotMatches = true, wantPlay = false, isForeground = true, isOverviewOpen = false))
        assertTrue(!shouldStartPreparedMedia(slotMatches = false, wantPlay = true, isForeground = true, isOverviewOpen = false))

        // 6. Autoplay MUST check effective mute state (explicitly unmuted clip never auto-resumes audibly)!
        assertTrue(isEligibleForSilentAutoplay(autoplay = true, effectiveMuted = true))
        assertTrue(!isEligibleForSilentAutoplay(autoplay = true, effectiveMuted = false))
        assertTrue(!isEligibleForSilentAutoplay(autoplay = false, effectiveMuted = true))

        // 7. NativePlayerPermitPool holds permits across delayed off-main-thread releases so live
        //    native MediaPlayer handle count NEVER exceeds 3!
        val pool = NativePlayerPermitPool(maxPermits = 3)
        kotlinx.coroutines.runBlocking {
            val jobs = (0 until 8).map {
                launch(kotlinx.coroutines.Dispatchers.Default) {
                    val permit = pool.acquire()
                    try {
                        kotlinx.coroutines.delay(25L)
                        assertTrue("live native handles must never exceed 3", pool.activeCount <= 3)
                    } finally {
                        permit.release()
                    }
                }
            }
            jobs.forEach { it.join() }
        }
        assertTrue("peak live native handles must be <= 3 (was ${pool.peakActiveCount})", pool.peakActiveCount <= 3)
        assertEquals(0, pool.activeCount)

        // 8. MediaPlayer() constructor failure MUST run inside try/catch, release the acquired
        //    native permit, revoke the guarded proxy URL, remove the slot, and transition UI to Failed!
        val revokedUrls = mutableListOf<String>()
        val coord = MediaPlaybackCoordinator(
            appContext = null,
            prepareProxyUrl = { "ok:http://127.0.0.1:4321/m/tok/s1.mp4" },
            revokeProxyUrl = { revokedUrls += it },
            mediaPlayerFactory = { throw RuntimeException("native_setup allocation failed") },
            mainDispatcher = kotlinx.coroutines.Dispatchers.Unconfined,
            ioDispatcher = kotlinx.coroutines.Dispatchers.Unconfined,
            useMainLooperHandler = false,
        )
        val failReq = MediaClipRequest(
            key = MediaKey(99L, "ctor-fail"),
            isVideo = true,
            srcUrl = "https://cdn.example/fail.mp4",
            muted = false,
            looping = false,
            autoplay = false,
        )
        val failState = coord.observe(failReq.key, failReq.muted)
        coord.togglePlay(failReq, interactive = true, surface = null)
        assertEquals(0, coord.activePermitCountForTest)
        assertEquals(0, coord.nativeSlotCountForTest)
        assertEquals(listOf("http://127.0.0.1:4321/m/tok/s1.mp4"), revokedUrls)
        assertEquals(MediaPlaybackStatus.Failed, failState.value.status)
        assertEquals("native_setup allocation failed", failState.value.error)
        coord.releaseAll()
    }

    @Test
    fun androidDropUriGuardBlocksFileSchemesAndUserQualifiedOwnFileProvider() {
        // Direct own FileProvider authority -> BLOCKED
        assertTrue(
            FilesPlatformBridge.isBlockedDropUriParts(
                scheme = "content",
                userInfo = null,
                authority = "dev.superapp.v2.fileprovider",
                encodedAuthority = "dev.superapp.v2.fileprovider",
                host = "dev.superapp.v2.fileprovider",
            ),
        )
        // Android user-qualified authority `content://0@dev.superapp.v2.fileprovider/...` -> BLOCKED!
        assertTrue(
            FilesPlatformBridge.isBlockedDropUriParts(
                scheme = "content",
                userInfo = "0",
                authority = "0@dev.superapp.v2.fileprovider",
                encodedAuthority = "0@dev.superapp.v2.fileprovider",
                host = "dev.superapp.v2.fileprovider",
            ),
        )
        // Percent-encoded `@` (`%40`) or uppercase authority -> BLOCKED!
        assertTrue(
            FilesPlatformBridge.isBlockedDropUriParts(
                scheme = "content",
                userInfo = null,
                authority = "10@DEV.SUPERAPP.V2.FILEPROVIDER",
                encodedAuthority = "10%40DEV.SUPERAPP.V2.FILEPROVIDER",
                host = "DEV.SUPERAPP.V2.FILEPROVIDER",
            ),
        )
        // `file://` scheme -> BLOCKED!
        assertTrue(
            FilesPlatformBridge.isBlockedDropUriParts(
                scheme = "file",
                userInfo = null,
                authority = "",
                encodedAuthority = "",
                host = "",
            ),
        )
        // Legitimate external Samsung My Files `content://` URI -> ALLOWED!
        assertTrue(
            !FilesPlatformBridge.isBlockedDropUriParts(
                scheme = "content",
                userInfo = null,
                authority = "com.sec.android.app.myfiles.FileProvider",
                encodedAuthority = "com.sec.android.app.myfiles.FileProvider",
                host = "com.sec.android.app.myfiles.FileProvider",
            ),
        )
    }

    @Test
    fun workspacePersistenceCommandsEncodeCleanly() {
        val saveJson = SnapshotCodec.encodeCommand(
            CoreCommand.SaveWorkspaceState(
                panelScrolls = mapOf(
                    "1" to HostPanelScrollInputDto(
                        bodyYDp = 240.5f,
                        bodyMeasured = true,
                        atBottom = false,
                        lists = mapOf(
                            "primary" to HostListScrollInputDto(
                                offsetYDp = 120f,
                                firstItemIndex = 6,
                                firstItemOffsetDp = 14f,
                            ),
                        ),
                    ),
                ),
                locusCameraDp = mapOf("1" to 96f),
                editorCursors = mapOf("2" to listOf(10, 18)),
            ),
        )
        assertTrue(saveJson.contains("\"type\":\"saveWorkspaceState\""))
        assertTrue(saveJson.contains("\"bodyYDp\":240.5"))
        assertTrue(saveJson.contains("\"firstItemIndex\":6"))
        assertTrue(saveJson.contains("\"locusCameraDp\":{\"1\":96.0}"))

        val consumeJson = SnapshotCodec.encodeCommand(
            CoreCommand.ConsumeRestoredScroll(panelId = 4L, body = true, listId = "primary"),
        )
        assertTrue(consumeJson.contains("\"type\":\"consumeRestoredScroll\""))
        assertTrue(consumeJson.contains("\"panelId\":4"))
    }
}
