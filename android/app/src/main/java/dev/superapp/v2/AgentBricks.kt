/**
 * Galaxy Fold 8 Jetpack Compose bricks for the live Agents app (`BrickDto.Conversation` and
 * `BrickDto.Composer`): inspectable live/frozen context pills, inline open-panel picker across
 * all Loci, paste-to-pill auto-detection, collapsible Thinking & Tool Call cards, prominent
 * Allow/Refuse approval cards, and 1-tap Claude 5.5 model selector. Zero Material3 dependency.
 */
package dev.superapp.v2

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

@Composable
internal fun ConversationBrick(
    panelId: Long,
    conv: ConversationViewDto,
    isCompactWidth: Boolean,
    interactive: Boolean,
    store: CoreStore,
) {
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (conv.apiKeyMissing) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(10.dp))
                    .background(SuperappColors.InsetBg)
                    .border(1.dp, SuperappColors.Border, RoundedCornerShape(10.dp))
                    .padding(12.dp),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "Anthropic API key not configured. Add your sk-ant-… key in Agent Settings.",
                    fontSize = 12.5.sp,
                    lineHeight = 17.sp,
                    color = SuperappColors.InkSecondary,
                    modifier = Modifier.weight(1f),
                )
                if (interactive) {
                    AgentPillAction(
                        label = "Settings",
                        strong = true,
                        onClick = {
                            store.openNavTarget(
                                panelId = panelId,
                                target = NavTargetDto("agent.settings", "anthropic", "Agent Settings"),
                                asPreview = false,
                            )
                        },
                    )
                }
            }
        }

        if (conv.activeRunIsRemote) {
            val origin = conv.activeOriginDeviceName?.takeIf { it.isNotBlank() } ?: "another device"
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(SuperappColors.InsetBg)
                    .border(1.dp, SuperappColors.Border, RoundedCornerShape(8.dp))
                    .padding(horizontal = 11.dp, vertical = 8.dp),
            ) {
                Text(
                    text = "Running on $origin · Stop, Refuse, or Continue Here from the footer",
                    fontFamily = SuperappColors.Mono,
                    fontSize = 11.sp,
                    color = SuperappColors.InkSecondary,
                )
            }
        }

        if (conv.syncExcluded) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(SuperappColors.InsetBg)
                    .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(8.dp))
                    .padding(horizontal = 11.dp, vertical = 7.dp),
            ) {
                Text(
                    text = "Local only · not synced to other devices (use Share to Sync in footer)",
                    fontFamily = SuperappColors.Mono,
                    fontSize = 11.sp,
                    color = SuperappColors.InkMuted,
                )
            }
        }

        if (conv.turns.isEmpty() && conv.streamTail == null) {
            Text(
                text = conv.emptyHint,
                fontSize = 13.5.sp,
                lineHeight = 20.sp,
                color = SuperappColors.InkMuted,
                modifier = Modifier.padding(vertical = 18.dp),
            )
        }

        for (turn in conv.turns) {
            if (turn.isUser) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(10.dp))
                        .background(SuperappColors.InsetBg)
                        .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(10.dp))
                        .padding(12.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    if (turn.contexts.isNotEmpty()) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .then(if (interactive) Modifier.horizontalScroll(rememberScrollState()) else Modifier),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            for (pill in turn.contexts) {
                                Row(
                                    modifier = Modifier
                                        .clip(RoundedCornerShape(7.dp))
                                        .background(SuperappColors.Surface)
                                        .border(1.dp, SuperappColors.Border, RoundedCornerShape(7.dp))
                                        .then(
                                            if (interactive) {
                                                Modifier.clickable { store.inspectFrozenPill(pill) }
                                            } else {
                                                Modifier
                                            }
                                        )
                                        .padding(horizontal = 8.dp, vertical = 5.dp),
                                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Text(
                                        text = "CTX",
                                        fontFamily = SuperappColors.Mono,
                                        fontSize = 9.5.sp,
                                        color = SuperappColors.InkMuted,
                                    )
                                    Text(
                                        text = pill.title,
                                        fontSize = 11.5.sp,
                                        fontWeight = FontWeight.Medium,
                                        color = SuperappColors.Ink,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }
                        }
                    }

                    if (turn.text.isNotEmpty()) {
                        SelectionContainer {
                            Text(
                                text = turn.text,
                                fontSize = 14.sp,
                                lineHeight = 20.sp,
                                color = SuperappColors.Ink,
                            )
                        }
                    }
                }
            } else {
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    val thinking = turn.thinking
                    if (!thinking.isNullOrBlank()) {
                        val arrow = if (turn.thinkingExpanded) "▾" else "▸"
                        Text(
                            text = "$arrow Thinking (${thinking.length} chars)",
                            fontFamily = SuperappColors.Mono,
                            fontSize = 11.sp,
                            color = SuperappColors.InkMuted,
                            modifier = if (interactive) {
                                Modifier.clickable { store.toggleAgentThinking(panelId, turn.id) }
                            } else {
                                Modifier
                            },
                        )
                        if (turn.thinkingExpanded) {
                            SelectionContainer {
                                Box(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .clip(RoundedCornerShape(8.dp))
                                        .background(SuperappColors.InsetBg)
                                        .padding(10.dp),
                                ) {
                                    Text(
                                        text = thinking,
                                        fontSize = 12.sp,
                                        lineHeight = 17.sp,
                                        color = SuperappColors.InkSecondary,
                                    )
                                }
                            }
                        }
                    }

                    if (turn.serverSearches.isNotEmpty()) {
                        Text(
                            text = "Tool search: ${turn.serverSearches.joinToString(" · ")}",
                            fontFamily = SuperappColors.Mono,
                            fontSize = 10.5.sp,
                            color = SuperappColors.InkMuted,
                        )
                    }

                    for (call in turn.calls) {
                        ToolCallCardCompose(
                            panelId = panelId,
                            chatId = conv.chatId ?: "",
                            call = call,
                            interactive = interactive,
                            store = store,
                        )
                    }

                    val richBody = turn.richBody
                    if (richBody != null && richBody.blocks.isNotEmpty()) {
                        RichDocumentBrick(
                            panelId = panelId,
                            doc = richBody,
                            isCompactWidth = isCompactWidth,
                            interactive = interactive,
                            store = store,
                            idPrefix = "t-${turn.id}",
                        )
                    } else if (turn.text.isNotBlank()) {
                        SelectionContainer {
                            Text(
                                text = turn.text,
                                fontSize = 14.5.sp,
                                lineHeight = 22.sp,
                                color = SuperappColors.Ink,
                            )
                        }
                    }

                    val meta = listOfNotNull(turn.usageLabel, turn.stopReasonLabel)
                    if (meta.isNotEmpty()) {
                        Text(
                            text = meta.joinToString(" · "),
                            fontFamily = SuperappColors.Mono,
                            fontSize = 10.sp,
                            color = SuperappColors.InkMuted,
                        )
                    }
                }
            }
        }

        val tail = conv.streamTail
        if (tail != null) {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (tail.thinking.isNotBlank()) {
                    Text(
                        text = tail.thinking,
                        fontSize = 12.sp,
                        lineHeight = 17.sp,
                        color = SuperappColors.InkMuted,
                    )
                }
                val streamRich = conv.streamRichBody
                if (streamRich != null && streamRich.blocks.isNotEmpty()) {
                    RichDocumentBrick(
                        panelId = panelId,
                        doc = streamRich,
                        isCompactWidth = isCompactWidth,
                        interactive = interactive,
                        store = store,
                        idPrefix = "stream",
                    )
                } else if (tail.text.isNotEmpty()) {
                    SelectionContainer {
                        Text(
                            text = tail.text,
                            fontSize = 14.5.sp,
                            lineHeight = 22.sp,
                            color = SuperappColors.Ink,
                        )
                    }
                }
                Text(
                    text = "Claude is responding…",
                    fontFamily = SuperappColors.Mono,
                    fontSize = 11.sp,
                    color = SuperappColors.InkMuted,
                )
            }
        }

        val err = conv.errorBanner
        if (err != null) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(9.dp))
                    .background(SuperappColors.AlertSoft)
                    .border(1.dp, SuperappColors.Alert, RoundedCornerShape(9.dp))
                    .padding(11.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = err,
                    fontSize = 12.5.sp,
                    lineHeight = 17.sp,
                    color = SuperappColors.Alert,
                    modifier = Modifier.weight(1f),
                )
                if (interactive) {
                    AgentPillAction(
                        label = "Retry",
                        strong = false,
                        alert = true,
                        onClick = { store.runPanelAction(panelId, "agent.retry") },
                    )
                }
            }
        }
    }
}

/**
 * Renders native Rust-owned AI approval cards injected above a custom panel's JS tree.
 * Strictly outside custom-panel JS control: neither labels nor Allow/Refuse handlers can be
 * altered or spoofed by panel scripts.
 */
@Composable
internal fun PanelApprovalsBrick(
    panelId: Long,
    cards: List<PanelApprovalCardDto>,
    interactive: Boolean,
    store: CoreStore,
) {
    if (cards.isEmpty()) return
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        for (card in cards) {
            if (!interactive) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(9.dp))
                        .background(SuperappColors.Surface)
                        .border(1.dp, SuperappColors.BorderFocused, RoundedCornerShape(9.dp))
                        .padding(10.dp),
                    verticalArrangement = Arrangement.spacedBy(3.dp),
                ) {
                    Text(
                        text = "AI APPROVAL · ${card.actionName}",
                        fontFamily = SuperappColors.Mono,
                        fontSize = 10.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = SuperappColors.Ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (card.originLabel.isNotBlank()) {
                        Text(
                            text = card.originLabel,
                            fontFamily = SuperappColors.Mono,
                            fontSize = 10.sp,
                            color = SuperappColors.InkMuted,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
                continue
            }

            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(10.dp))
                    .background(SuperappColors.Surface)
                    .border(1.5.dp, SuperappColors.BorderFocused, RoundedCornerShape(10.dp))
                    .padding(12.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "AI APPROVAL · ${card.actionName}",
                        fontFamily = SuperappColors.Mono,
                        fontSize = 10.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = SuperappColors.Ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    Box(
                        modifier = Modifier
                            .clip(RoundedCornerShape(5.dp))
                            .border(1.dp, SuperappColors.Border, RoundedCornerShape(5.dp))
                            .clickable {
                                val label = if (card.originLabel.isBlank()) {
                                    "Panel AI Run"
                                } else {
                                    "AI · ${card.originLabel}"
                                }
                                store.openNavTarget(
                                    panelId = panelId,
                                    target = NavTargetDto(
                                        kind = "agent.session",
                                        arg = "chat:${card.chatId}",
                                        label = label,
                                    ),
                                    asPreview = false,
                                )
                            }
                            .padding(horizontal = 7.dp, vertical = 3.dp),
                    ) {
                        Text(
                            text = "Inspect Run",
                            fontFamily = SuperappColors.Mono,
                            fontSize = 10.5.sp,
                            color = SuperappColors.InkSecondary,
                        )
                    }
                }

                val metaParts = buildList {
                    if (card.originLabel.isNotBlank()) add(card.originLabel)
                    if (card.summaryLabel.isNotBlank() && card.summaryLabel != card.actionName) {
                        add(card.summaryLabel)
                    }
                }
                if (metaParts.isNotEmpty()) {
                    Text(
                        text = metaParts.joinToString(" · "),
                        fontFamily = SuperappColors.Mono,
                        fontSize = 10.5.sp,
                        color = SuperappColors.InkMuted,
                    )
                }

                if (card.promptPreview.isNotBlank()) {
                    SelectionContainer {
                        Text(
                            text = card.promptPreview,
                            fontSize = 12.sp,
                            lineHeight = 17.sp,
                            color = SuperappColors.InkSecondary,
                        )
                    }
                }

                if (card.inputFields.isNotEmpty() || card.inputJson.isNotBlank()) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(8.dp))
                            .background(SuperappColors.InsetBg)
                            .padding(9.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        if (card.inputFields.isNotEmpty()) {
                            for (field in card.inputFields) {
                                val isLongCode = field.value.length > 240 || field.value.contains('\n')
                                if (isLongCode) {
                                    Column(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .heightIn(max = 280.dp)
                                            .verticalScroll(rememberScrollState()),
                                    ) {
                                        Text(
                                            text = "${field.key}:\n${field.value}",
                                            fontFamily = SuperappColors.Mono,
                                            fontSize = 11.5.sp,
                                            color = SuperappColors.Ink,
                                        )
                                    }
                                } else {
                                    Text(
                                        text = "${field.key}: ${field.value}",
                                        fontFamily = SuperappColors.Mono,
                                        fontSize = 11.5.sp,
                                        color = SuperappColors.Ink,
                                    )
                                }
                            }
                        } else {
                            Text(
                                text = card.inputJson,
                                fontFamily = SuperappColors.Mono,
                                fontSize = 11.5.sp,
                                color = SuperappColors.Ink,
                            )
                        }
                    }
                }

                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    if (card.allowEnabled) {
                        AgentPillAction(
                            label = "Allow",
                            strong = true,
                            onClick = {
                                store.resolveAgentApproval(
                                    chatId = card.chatId,
                                    runId = card.runId,
                                    callId = card.callId,
                                    allow = true,
                                )
                            },
                        )
                    } else {
                        Box(
                            modifier = Modifier
                                .clip(RoundedCornerShape(7.dp))
                                .background(SuperappColors.InsetBg)
                                .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(7.dp))
                                .padding(horizontal = 10.dp, vertical = 7.dp),
                        ) {
                            Text(
                                text = "Allow (origin device only)",
                                fontSize = 11.5.sp,
                                color = SuperappColors.InkMuted,
                            )
                        }
                    }
                    AgentPillAction(
                        label = "Refuse",
                        strong = false,
                        alert = true,
                        onClick = {
                            store.resolveAgentApproval(
                                chatId = card.chatId,
                                runId = card.runId,
                                callId = card.callId,
                                allow = false,
                            )
                        },
                    )
                }
            }
        }
    }
}

@Composable
private fun ToolCallCardCompose(
    panelId: Long,
    chatId: String,
    call: ToolCallCardViewDto,
    interactive: Boolean,
    store: CoreStore,
) {
    if (call.status == "awaiting_approval") {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(10.dp))
                .background(SuperappColors.Surface)
                .border(1.5.dp, SuperappColors.BorderFocused, RoundedCornerShape(10.dp))
                .padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                text = "APPROVAL REQUIRED · ${call.actionName}",
                fontFamily = SuperappColors.Mono,
                fontSize = 10.5.sp,
                fontWeight = FontWeight.SemiBold,
                color = SuperappColors.Ink,
            )
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(SuperappColors.InsetBg)
                    .padding(9.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                if (call.inputFields.isNotEmpty()) {
                    for (field in call.inputFields) {
                        val isLongCode = field.value.length > 240 || field.value.contains('\n')
                        if (isLongCode) {
                            Column(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .heightIn(max = 280.dp)
                                    .then(
                                        if (interactive) {
                                            Modifier.verticalScroll(rememberScrollState())
                                        } else {
                                            Modifier
                                        },
                                    ),
                            ) {
                                Text(
                                    text = "${field.key}:\n${field.value}",
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 11.5.sp,
                                    color = SuperappColors.Ink,
                                )
                            }
                        } else {
                            Text(
                                text = "${field.key}: ${field.value}",
                                fontFamily = SuperappColors.Mono,
                                fontSize = 11.5.sp,
                                color = SuperappColors.Ink,
                            )
                        }
                    }
                } else {
                    Text(
                        text = call.inputJson,
                        fontFamily = SuperappColors.Mono,
                        fontSize = 11.5.sp,
                        color = SuperappColors.Ink,
                    )
                }
            }
            val decisionNote = call.remoteDecisionNote
            if (!decisionNote.isNullOrBlank()) {
                Text(
                    text = decisionNote,
                    fontFamily = SuperappColors.Mono,
                    fontSize = 11.sp,
                    color = SuperappColors.InkSecondary,
                )
            }
            if (interactive) {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    if (call.allowEnabled) {
                        AgentPillAction(
                            label = "Allow",
                            strong = true,
                            onClick = {
                                store.resolveAgentApproval(chatId, call.runId, call.callId, allow = true)
                            },
                        )
                    } else {
                        Box(
                            modifier = Modifier
                                .clip(RoundedCornerShape(7.dp))
                                .background(SuperappColors.InsetBg)
                                .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(7.dp))
                                .padding(horizontal = 10.dp, vertical = 7.dp),
                        ) {
                            Text(
                                text = "Allow (origin device only)",
                                fontSize = 11.5.sp,
                                color = SuperappColors.InkMuted,
                            )
                        }
                    }
                    AgentPillAction(
                        label = "Refuse",
                        strong = false,
                        alert = true,
                        onClick = {
                            store.resolveAgentApproval(chatId, call.runId, call.callId, allow = false)
                        },
                    )
                }
            }
        }
        return
    }

    val isAlert = call.status == "failed" || call.status == "refused"
    val glyph = when (call.status) {
        "done" -> "✓"
        "failed", "refused" -> "✕"
        "cancelled" -> "–"
        else -> "…"
    }
    val label = if (call.summaryLabel.isBlank()) {
        call.actionName
    } else {
        "${call.actionName} · ${call.summaryLabel}"
    }
    val arrow = if (call.expanded) "▾" else "▸"

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(8.dp))
            .background(SuperappColors.InsetBg)
            .border(
                1.dp,
                if (isAlert) SuperappColors.Alert else SuperappColors.BorderSubtle,
                RoundedCornerShape(8.dp),
            ),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .then(
                    if (interactive) {
                        Modifier.clickable { store.toggleAgentCall(panelId, call.callId) }
                    } else {
                        Modifier
                    }
                )
                .padding(horizontal = 10.dp, vertical = 8.dp),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = glyph,
                fontFamily = SuperappColors.Mono,
                fontSize = 11.sp,
                color = if (isAlert) SuperappColors.Alert else SuperappColors.InkMuted,
            )
            Text(
                text = label,
                fontFamily = SuperappColors.Mono,
                fontSize = 11.sp,
                color = SuperappColors.InkSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            Text(
                text = arrow,
                fontSize = 11.sp,
                color = SuperappColors.InkMuted,
            )
        }
        if (call.expanded) {
            SelectionContainer {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 10.dp, end = 10.dp, bottom = 9.dp),
                    verticalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    Text(
                        text = "input: ${call.inputJson}",
                        fontFamily = SuperappColors.Mono,
                        fontSize = 11.sp,
                        color = SuperappColors.InkSecondary,
                    )
                    if (!call.outputPreview.isNullOrBlank()) {
                        Text(
                            text = "output: ${call.outputPreview}",
                            fontFamily = SuperappColors.Mono,
                            fontSize = 11.sp,
                            color = SuperappColors.Ink,
                        )
                    }
                }
            }
        }
    }
}

@Composable
internal fun ComposerBrick(
    panelId: Long,
    comp: ComposerViewDto,
    isPanelFocused: Boolean,
    inSidebar: Boolean,
    isFullscreen: Boolean,
    interactive: Boolean,
    autoFocus: Boolean,
    store: CoreStore,
) {
    val scrollStore = LocalPanelScrollStore.current
    val keyboardController = if (interactive) LocalSoftwareKeyboardController.current else null
    var composerValue by remember(panelId) {
        mutableStateOf(scrollStore.textFieldValueFor(panelId, "composer", comp.text))
    }
    var pickerValue by remember(panelId) {
        mutableStateOf(scrollStore.textFieldValueFor(panelId, "picker", comp.pickerQuery))
    }
    var composerFocused by remember(panelId) { mutableStateOf(false) }
    var pickerFocused by remember(panelId) { mutableStateOf(false) }
    val focusRequester = remember(panelId) { FocusRequester() }
    val pickerFocusRequester = remember(panelId) { FocusRequester() }

    LaunchedEffect(comp.text) {
        if (comp.text != composerValue.text) {
            val clamped = composerValue.selection.end.coerceIn(0, comp.text.length)
            val next = TextFieldValue(comp.text, TextRange(clamped))
            composerValue = next
            scrollStore.updateTextFieldValue(panelId, "composer", next)
        }
    }
    LaunchedEffect(comp.pickerQuery) {
        if (comp.pickerQuery != pickerValue.text) {
            val clamped = pickerValue.selection.end.coerceIn(0, comp.pickerQuery.length)
            val next = TextFieldValue(comp.pickerQuery, TextRange(clamped))
            pickerValue = next
            scrollStore.updateTextFieldValue(panelId, "picker", next)
        }
    }
    LaunchedEffect(panelId, interactive, isPanelFocused, autoFocus, comp.pickerOpen) {
        if (!interactive || !isPanelFocused) return@LaunchedEffect
        if (comp.pickerOpen && scrollStore.isInputFocused(panelId, "picker")) {
            runCatching { pickerFocusRequester.requestFocus() }
            keyboardController?.show()
        } else if (
            scrollStore.isInputFocused(panelId, "composer") ||
            (autoFocus && !comp.pickerOpen)
        ) {
            runCatching { focusRequester.requestFocus() }
            if (scrollStore.isInputFocused(panelId, "composer")) {
                keyboardController?.show()
            }
        }
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .background(SuperappColors.Surface)
            .padding(top = 8.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        // Inline `+ Context` open-panel picker across all Loci
        if (comp.pickerOpen && interactive) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(10.dp))
                    .background(SuperappColors.OverlayBg)
                    .border(1.dp, SuperappColors.BorderFocused, RoundedCornerShape(10.dp))
                    .padding(10.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Box(
                        modifier = Modifier
                            .weight(1f)
                            .clip(RoundedCornerShape(7.dp))
                            .background(SuperappColors.InsetBg)
                            .padding(horizontal = 9.dp, vertical = 6.dp),
                    ) {
                        if (comp.pickerQuery.isEmpty()) {
                            Text(
                                text = "Filter open panels…",
                                fontSize = 12.sp,
                                color = SuperappColors.InkMuted,
                            )
                        }
                        BasicTextField(
                            value = pickerValue,
                            onValueChange = { next ->
                                val textChanged = next.text != pickerValue.text
                                pickerValue = next
                                scrollStore.updateTextFieldValue(panelId, "picker", next)
                                if (textChanged) {
                                    store.setComposerPickerQuery(panelId, next.text)
                                }
                            },
                            singleLine = true,
                            textStyle = TextStyle(
                                color = SuperappColors.Ink,
                                fontSize = 12.sp,
                                fontFamily = SuperappColors.Mono,
                            ),
                            cursorBrush = SolidColor(SuperappColors.Ink),
                            modifier = Modifier
                                .fillMaxWidth()
                                .focusRequester(pickerFocusRequester)
                                .onFocusChanged { fs ->
                                    val prev = pickerFocused
                                    pickerFocused = fs.isFocused
                                    if (fs.isFocused) {
                                        scrollStore.setInputFocused(panelId, "picker")
                                    } else if (
                                        prev &&
                                        !scrollStore.isPanelRemounting(
                                            store.snapshot.value,
                                            panelId,
                                            inSidebar,
                                            isFullscreen,
                                        )
                                    ) {
                                        scrollStore.clearInputFocusIfMatches(panelId, "picker")
                                    }
                                },
                        )
                    }
                    AgentPillAction(
                        label = "Close",
                        strong = false,
                        onClick = { store.toggleComposerPicker(panelId, open = false) },
                    )
                }
                if (comp.pickerOptions.isEmpty()) {
                    Text(
                        text = "No matching open panels.",
                        fontSize = 12.sp,
                        color = SuperappColors.InkMuted,
                    )
                } else {
                    for ((idx, opt) in comp.pickerOptions.take(6).withIndex()) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(7.dp))
                                .background(
                                    if (idx == comp.pickerSelected) SuperappColors.CursorBg
                                    else SuperappColors.OverlayBg,
                                )
                                .clickable { store.confirmComposerPicker(panelId, idx) }
                                .padding(horizontal = 8.dp, vertical = 7.dp),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = opt.kindLabel,
                                fontFamily = SuperappColors.Mono,
                                fontSize = 10.sp,
                                color = SuperappColors.InkMuted,
                            )
                            Text(
                                text = opt.title,
                                fontSize = 12.5.sp,
                                color = SuperappColors.Ink,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f),
                            )
                            Text(
                                text = if (opt.alreadyAttached) "✓ ${opt.locationLabel}" else opt.locationLabel,
                                fontFamily = SuperappColors.Mono,
                                fontSize = 10.sp,
                                color = SuperappColors.InkMuted,
                            )
                        }
                    }
                }
            }
        }

        // Live Context Pills row (tap pill body -> inspect; tap × -> remove)
        if (comp.pills.isNotEmpty()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .then(if (interactive) Modifier.horizontalScroll(rememberScrollState()) else Modifier),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                comp.pills.forEachIndexed { idx, pill ->
                    Row(
                        modifier = Modifier
                            .clip(RoundedCornerShape(7.dp))
                            .background(SuperappColors.InsetBg)
                            .border(1.dp, SuperappColors.Border, RoundedCornerShape(7.dp)),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Row(
                            modifier = Modifier
                                .then(
                                    if (interactive) {
                                        Modifier.clickable {
                                            store.inspectLivePill(pill.kind, pill.arg)
                                        }
                                    } else {
                                        Modifier
                                    }
                                )
                                .padding(start = 8.dp, end = 6.dp, top = 5.dp, bottom = 5.dp),
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                text = pill.kindLabel,
                                fontFamily = SuperappColors.Mono,
                                fontSize = 9.5.sp,
                                color = SuperappColors.InkMuted,
                            )
                            Text(
                                text = pill.title,
                                fontSize = 11.5.sp,
                                fontWeight = FontWeight.Medium,
                                color = SuperappColors.Ink,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        if (interactive) {
                            Box(
                                modifier = Modifier
                                    .clickable { store.removeComposerPill(panelId, idx) }
                                    .padding(horizontal = 7.dp, vertical = 5.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = "×",
                                    fontSize = 12.sp,
                                    color = SuperappColors.InkMuted,
                                )
                            }
                        }
                    }
                }
            }
        }

        // Multiline composer input (detects pasted `superapp-panel:` context automatically!)
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 48.dp, max = 140.dp)
                .clip(RoundedCornerShape(10.dp))
                .background(SuperappColors.InsetBg)
                .border(1.dp, SuperappColors.Border, RoundedCornerShape(10.dp))
                .padding(horizontal = 12.dp, vertical = 10.dp),
        ) {
            if (composerValue.text.isEmpty()) {
                Text(
                    text = comp.placeholder,
                    fontSize = 13.sp,
                    color = SuperappColors.InkMuted,
                )
            }
            if (interactive) {
                BasicTextField(
                    value = composerValue,
                    onValueChange = { next ->
                        val inserted = extractInsertedSubstring(composerValue.text, next.text)
                        val insertedTrimmed = inserted.trimStart()
                        if (isValidPanelContextHeader(insertedTrimmed)) {
                            // Valid `superapp-panel: <kind> "<arg>"` header -> convert to pill while
                            // preserving any text the user already typed!
                            store.pastePanelContext(
                                panelId,
                                insertedTrimmed,
                                appendIfNotContext = false,
                            )
                        } else {
                            // Ordinary text edit (including non-header prose starting with
                            // `superapp-panel:`): commit verbatim so zero text is ever lost.
                            val textChanged = next.text != composerValue.text
                            composerValue = next
                            scrollStore.updateTextFieldValue(panelId, "composer", next)
                            if (textChanged) {
                                store.editPanelText(panelId, next.text)
                            }
                        }
                    },
                    textStyle = TextStyle(
                        color = SuperappColors.Ink,
                        fontSize = 13.5.sp,
                        lineHeight = 19.sp,
                        fontFamily = SuperappColors.Sans,
                    ),
                    cursorBrush = SolidColor(SuperappColors.Ink),
                    modifier = Modifier
                        .fillMaxWidth()
                        .focusRequester(focusRequester)
                        .onFocusChanged { fs ->
                            val prev = composerFocused
                            composerFocused = fs.isFocused
                            if (fs.isFocused) {
                                scrollStore.setInputFocused(panelId, "composer")
                            } else if (
                                prev &&
                                !scrollStore.isPanelRemounting(
                                    store.snapshot.value,
                                    panelId,
                                    inSidebar,
                                    isFullscreen,
                                )
                            ) {
                                scrollStore.clearInputFocusIfMatches(panelId, "composer")
                            }
                        },
                )
            } else if (composerValue.text.isNotEmpty()) {
                Text(
                    text = composerValue.text,
                    fontSize = 13.5.sp,
                    color = SuperappColors.Ink,
                )
            }
        }

        // Utility row: `+ Context`, Paste Context, Model selector, and Send / Stop
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Row(
                modifier = Modifier
                    .weight(1f)
                    .then(if (interactive) Modifier.horizontalScroll(rememberScrollState()) else Modifier),
                horizontalArrangement = Arrangement.spacedBy(5.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (interactive) {
                    AgentPillAction(
                        label = "+ Context",
                        strong = comp.pickerOpen,
                        onClick = { store.toggleComposerPicker(panelId) },
                    )
                    AgentPillAction(
                        label = "Paste",
                        strong = false,
                        onClick = {
                            val clip = store.readClipboardText()
                            if (!clip.isNullOrBlank()) {
                                store.pastePanelContext(panelId, clip)
                            }
                        },
                    )
                }
                for (opt in comp.modelOptions) {
                    val active = opt.value == comp.modelId
                    AgentPillAction(
                        label = opt.label,
                        strong = active,
                        onClick = {
                            if (interactive && !comp.modelLocked) {
                                store.selectAgentModel(panelId, opt.value)
                            }
                        },
                    )
                }
            }

            if (interactive) {
                if (comp.busy) {
                    AgentPillAction(
                        label = "Stop",
                        strong = false,
                        alert = true,
                        onClick = { store.runPanelAction(panelId, "agent.stop") },
                    )
                } else {
                    val canSend = composerValue.text.isNotBlank()
                    AgentPillAction(
                        label = "Send",
                        strong = canSend,
                        onClick = {
                            if (canSend) {
                                store.sendAgentComposer(panelId)
                            }
                        },
                    )
                }
            }
        }
    }
}

@Composable
private fun AgentPillAction(
    label: String,
    strong: Boolean,
    alert: Boolean = false,
    onClick: () -> Unit,
) {
    val bg = when {
        alert -> SuperappColors.AlertSoft
        strong -> SuperappColors.Ink
        else -> SuperappColors.InsetBg
    }
    val border = when {
        alert -> SuperappColors.Alert
        strong -> SuperappColors.Ink
        else -> SuperappColors.Border
    }
    val fg = when {
        alert -> SuperappColors.Alert
        strong -> SuperappColors.InkInverse
        else -> SuperappColors.InkSecondary
    }
    Box(
        modifier = Modifier
            .clip(RoundedCornerShape(7.dp))
            .background(bg)
            .border(1.dp, border, RoundedCornerShape(7.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = 9.dp, vertical = 6.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text = label,
            fontSize = 11.5.sp,
            fontWeight = FontWeight.Medium,
            color = fg,
            maxLines = 1,
        )
    }
}

/**
 * Computes the inserted substring between [previous] and [next] (longest common prefix/suffix diff),
 * handling BOTH insertions AND replacements shorter than the selected text so pasting a valid
 * `superapp-panel:` clipboard payload over a longer selection converts cleanly to a context pill.
 */
internal fun extractInsertedSubstring(previous: String, next: String): String {
    if (next.isEmpty() || next == previous) return ""
    var prefixLen = 0
    val minLen = minOf(previous.length, next.length)
    while (prefixLen < minLen && previous[prefixLen] == next[prefixLen]) {
        prefixLen++
    }
    var suffixLen = 0
    val maxSuffix = minLen - prefixLen
    while (
        suffixLen < maxSuffix &&
        previous[previous.length - 1 - suffixLen] == next[next.length - 1 - suffixLen]
    ) {
        suffixLen++
    }
    val endIdx = next.length - suffixLen
    return if (endIdx > prefixLen) next.substring(prefixLen, endIdx) else ""
}

/**
 * Strictly mirrors Rust's `parse_panel_context_header` (`crates/core/src/panel.rs`):
 * - First line starts with `"superapp-panel: "` (exact trailing space).
 * - Followed by `<kind> <json-string-arg>` separated by an ASCII space `' '`.
 * - `<kind>` is non-empty and restricted to `[A-Za-z0-9._-]`.
 * - `<arg>` is a strictly valid JSON string literal (exact same escape grammar as `unescape_json_string`).
 * Anything else returns `false` so malformed text is NEVER dropped on paste.
 */
internal fun isValidPanelContextHeader(text: String): Boolean {
    if (text.isEmpty()) return false
    val nl = text.indexOf('\n')
    val firstLine = (if (nl >= 0) text.substring(0, nl) else text).trimEnd('\r')
    if (!firstLine.startsWith("superapp-panel: ")) return false
    val rest = firstLine.removePrefix("superapp-panel: ")
    val spaceIdx = rest.indexOf(' ')
    if (spaceIdx <= 0) return false
    val kind = rest.substring(0, spaceIdx).trim()
    if (kind.isEmpty()) return false
    if (!kind.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it == '.' || it == '_' || it == '-' }) {
        return false
    }
    val argRaw = rest.substring(spaceIdx + 1).trim()
    if (argRaw.length < 2 || argRaw.first() != '"' || argRaw.last() != '"') return false
    val inner = argRaw.substring(1, argRaw.length - 1)
    var i = 0
    while (i < inner.length) {
        val ch = inner[i]
        if (ch != '\\') {
            if (ch.code < 0x20 || ch == '"') return false
            i++
            continue
        }
        if (i + 1 >= inner.length) return false
        val esc = inner[i + 1]
        when (esc) {
            '"', '\\', '/', 'b', 'f', 'n', 'r', 't' -> i += 2
            'u' -> {
                if (i + 6 > inner.length) return false
                val hex = inner.substring(i + 2, i + 6)
                val code = hex.toIntOrNull(16) ?: return false
                // Reject unpaired UTF-16 surrogates (matches Rust `char::from_u32`).
                if (code in 0xD800..0xDFFF) return false
                i += 6
            }
            else -> return false
        }
    }
    return true
}
