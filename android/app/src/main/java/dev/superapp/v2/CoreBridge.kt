/**
 * JNI bridge (`libsuperapp_android.so`), `@Immutable` `@Serializable` snapshot DTOs,
 * strongly typed `CoreCommand` wire contract, and reactive `CoreStore` state holder
 * wrapping the shared Rust `superapp-core` engine.
 *
 * Dispatches serialized JSON commands synchronously to `ShellState`, preserves the
 * last known-good snapshot on decode/JNI errors, enforces monotonic revisions,
 * commits state before flushing OS effects (e.g., `CopyToClipboard`), and logs
 * any engine/FFI errors to Logcat.
 */
package dev.superapp.v2

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.State
import androidx.compose.runtime.mutableStateOf
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

object CoreBridge {
    init {
        System.loadLibrary("superapp_android")
    }

    external fun nativeInit(): String?
    external fun nativeInitWorkspace(dataDir: String): String?
    external fun nativeSaveWorkspaceState(payloadJson: String, flush: Boolean): Boolean
    external fun nativeInitMail(
        dataDir: String,
        cacheDir: String,
        gmailClientId: String?,
        credsBridge: AndroidCredentialBridge,
    ): String?
    external fun nativeMailWakeSeq(): Long
    external fun nativeDispatch(commandJson: String): String?
    external fun nativePrepareMediaProxyUrl(rawUrl: String): String?
    external fun nativeRevokeMediaProxyUrl(proxyUrl: String)
    external fun nativeRenderPdfPage(docId: Long, pageIndex: Int, targetWidthPx: Int): ByteArray?
    external fun nativeCopyPdfPageText(docId: Long, pageIndex: Int): String?
}

// =============================================================================
// Snapshot DTOs (1:1 with `crates/android-jni/src/dto.rs`)
// =============================================================================

@Immutable
@Serializable
data class RestoredListScrollDto(
    val offsetYDp: Float = 0f,
    val firstItemIndex: Int = 0,
    val firstItemOffsetDp: Float = 0f,
)

@Immutable
@Serializable
data class RestoredPanelScrollDto(
    val bodyYDp: Float = 0f,
    val atBottom: Boolean? = null,
    val lists: Map<String, RestoredListScrollDto> = emptyMap(),
    val contentReady: Boolean = true,
)

@Immutable
@Serializable
data class AppSnapshot(
    val revision: Long = 0,
    val activeLocus: Int = 0,
    val locusMru: List<Long> = emptyList(),
    val overviewOpen: Boolean = false,
    val overlay: String = "None",
    val launcherQuery: String = "",
    val launcherSelected: Int = 0,
    val launcherItems: List<LauncherItemDto> = emptyList(),
    val loci: List<LocusDto> = emptyList(),
    val panels: Map<String, PanelViewDto> = emptyMap(),
    val focusedPanelId: Long? = null,
    val previewPanelId: Long? = null,
    val fullscreenPanelId: Long? = null,
    val footer: FooterSnapshotDto = FooterSnapshotDto(),
    val focusedContext: PanelContextDto? = null,
    val history: List<NavEntryDto> = emptyList(),
    val historyCount: Int = 0,
    val historyCursor: Int = 0,
    val canNavBack: Boolean = false,
    val canNavForward: Boolean = false,
    val effectsTotal: Int = 0,
    val effectsFailed: Int = 0,
    val pendingEffects: List<EffectDto> = emptyList(),
    val mailWakeSeq: Long = 0,
    val nextTimerDelayMs: Long? = null,
    val lastError: String? = null,
    val restoredScrolls: Map<String, RestoredPanelScrollDto> = emptyMap(),
) {
    fun currentLocus(): LocusDto? = loci.getOrNull(activeLocus)
    fun panel(id: Long?): PanelViewDto? = id?.let { panels[it.toString()] }
}

@Immutable
@Serializable
data class LocusDto(
    val id: Long,
    val index: Int,
    val mainTitle: String,
    val mainPanelIds: List<Long>,
    val mainFocusedIndex: Int,
    val mainPreviewIndex: Int? = null,
    val sidebarOpen: Boolean,
    val sidebarCount: Int,
    val focusInSidebar: Boolean,
    val sidebarInfo: SidebarViewInfoDto? = null,
    val cameraXDp: Float? = null,
)

@Immutable
@Serializable
data class SidebarTabDto(
    val id: Long,
    val index: Int,
    val label: String,
    val depth: Int,
    val isActive: Boolean,
    val activePanelId: Long = 0L,
    val depthIndex: Int = 0,
    val leftParentTitle: String? = null,
    val rightChildTitle: String? = null,
)

@Immutable
@Serializable
data class SidebarViewInfoDto(
    val activePanel: Long,
    val activeHierarchyId: Long,
    val isFocused: Boolean,
    val leftParentId: Long? = null,
    val leftParentTitle: String? = null,
    val rightChildId: Long? = null,
    val rightChildTitle: String? = null,
    val depthIndex: Int,
    val depthLen: Int,
    val tabs: List<SidebarTabDto>,
)

@Immutable
@Serializable
data class PanelViewDto(
    val id: Long,
    val kind: String,
    val arg: String,
    val kindLabel: String,
    val eyebrow: String,
    val title: String,
    val about: String,
    val widthUnits: Int,
    val supportsLocalUndo: Boolean,
    val isEditable: Boolean,
    val customPanelGeneration: Long = 0L,
    val bricks: List<BrickDto>,
)

@Immutable
@Serializable
sealed interface BrickDto {
    @Immutable
    @Serializable
    @SerialName("header")
    data class Header(
        val eyebrow: String? = null,
        val title: String,
        val stats: List<InlineStatDto> = emptyList(),
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("listView")
    data class ListView(
        val model: ListViewModelDto,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("meta")
    data class Meta(
        val entries: List<MetaEntryDto>,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("text")
    data class Text(
        val blocks: List<TextBlockDto>,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("feed")
    data class Feed(
        val entries: List<FeedEntryDto>,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("editor")
    data class Editor(
        val label: String,
        val content: String,
        val placeholder: String,
        val status: String,
        val canUndo: Boolean,
        val canRedo: Boolean,
        val presentation: String = "card",
        val syntax: String = "plain",
        val styleSpans: List<SourceStyleSpanDto> = emptyList(),
        val readOnly: Boolean = false,
        val error: String? = null,
        val restoredSelectionStart: Int? = null,
        val restoredSelectionEnd: Int? = null,
        val restoredSelectionEpoch: Long = 0L,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("richDocument")
    data class RichDocument(
        val doc: RichDocDto,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("form")
    data class Form(
        val fields: List<FormFieldDto>,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("conversation")
    data class Conversation(
        val conversation: ConversationViewDto,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("composer")
    data class Composer(
        val composer: ComposerViewDto,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("custom")
    data class Custom(
        val node: CustomUiNodeDto,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("terminal")
    data class Terminal(
        val title: String,
        val status: String? = null,
        val desktopSupported: Boolean = false,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("timeGrid")
    data class TimeGrid(
        val model: TimeGridModelDto,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("monthGrid")
    data class MonthGrid(
        val model: MonthGridModelDto,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("timeTracks")
    data class TimeTracks(
        val model: TimeTracksModelDto,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("pathBar")
    data class PathBar(
        val model: PathBarModelDto,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("fileViewer")
    data class FileViewer(
        val model: FileViewerModelDto,
    ) : BrickDto

    @Immutable
    @Serializable
    @SerialName("panelApprovals")
    data class PanelApprovals(
        val cards: List<PanelApprovalCardDto>,
    ) : BrickDto
}

@Immutable
@Serializable
data class SourceStyleSpanDto(
    val start: Int,
    val end: Int,
    val bold: Boolean,
    val italic: Boolean,
    val dim: Boolean,
)

@Immutable
@Serializable
data class PathCrumbDto(
    val label: String,
    val path: String,
)

@Immutable
@Serializable
data class PathCompletionItemDto(
    val label: String,
    val detail: String = "",
    val value: String,
    val isDir: Boolean = false,
)

@Immutable
@Serializable
sealed interface PathBarModeDto {
    @Immutable
    @Serializable
    @SerialName("breadcrumbs")
    data object Breadcrumbs : PathBarModeDto

    @Immutable
    @Serializable
    @SerialName("goTo")
    data class GoTo(
        val input: String = "",
        val completions: List<PathCompletionItemDto> = emptyList(),
        val selected: Int = 0,
    ) : PathBarModeDto

    @Immutable
    @Serializable
    @SerialName("newDir")
    data class NewDir(
        val input: String = "",
    ) : PathBarModeDto

    @Immutable
    @Serializable
    @SerialName("rename")
    data class Rename(
        val input: String = "",
        val selectAllOnce: Boolean = false,
    ) : PathBarModeDto

    @Immutable
    @Serializable
    @SerialName("confirmDelete")
    data class ConfirmDelete(
        val paths: List<String> = emptyList(),
        val summary: String = "",
    ) : PathBarModeDto
}

@Immutable
@Serializable
data class PathBarModelDto(
    val panelId: Long,
    val crumbs: List<PathCrumbDto> = emptyList(),
    val sortLabel: String? = null,
    val hiddenShown: Boolean = false,
    val mode: PathBarModeDto = PathBarModeDto.Breadcrumbs,
    val statusMessage: String? = null,
    val statusIsError: Boolean = false,
    val permissionRequired: Boolean = false,
)

@Immutable
@Serializable
data class PdfPageDimDto(
    val widthPt: Int,
    val heightPt: Int,
)

@Immutable
@Serializable
data class ArchiveEntryRowDto(
    val path: String,
    val isDir: Boolean = false,
    val sizeBytes: Long = 0L,
)

@Immutable
@Serializable
sealed interface FileViewerContentDto {
    @Immutable
    @Serializable
    @SerialName("loading")
    data class Loading(val label: String = "Loading…") : FileViewerContentDto

    @Immutable
    @Serializable
    @SerialName("error")
    data class Error(val message: String) : FileViewerContentDto

    @Immutable
    @Serializable
    @SerialName("empty")
    data class Empty(val message: String) : FileViewerContentDto

    @Immutable
    @Serializable
    @SerialName("text")
    data class Text(
        val content: String = "",
        val monospace: Boolean = false,
        val truncatedAt: Long? = null,
        val totalBytes: Long = 0L,
    ) : FileViewerContentDto

    @Immutable
    @Serializable
    @SerialName("image")
    data class Image(
        val localPath: String,
        val pixelWidth: Int = 0,
        val pixelHeight: Int = 0,
        val fitMode: String = "fitPage",
        val zoomPercent: Int = 100,
    ) : FileViewerContentDto

    @Immutable
    @Serializable
    @SerialName("pdf")
    data class Pdf(
        val docId: Long = 0L,
        val localPath: String = "",
        val pageCount: Int = 0,
        val pages: List<PdfPageDimDto> = emptyList(),
        val fitMode: String = "fitWidth",
        val zoomPercent: Int = 100,
        val currentPage: Int = 0,
        val scrollRequestSeq: Long = 0L,
        val copyProgress: String? = null,
    ) : FileViewerContentDto

    @Immutable
    @Serializable
    @SerialName("media")
    data class Media(
        val mediaId: Long = 0L,
        val localPath: String = "",
        val isVideo: Boolean = false,
        val aspectW: Int? = null,
        val aspectH: Int? = null,
        val playing: Boolean = false,
        val positionMs: Long = 0L,
        val durationMs: Long? = null,
        val error: String? = null,
    ) : FileViewerContentDto

    @Immutable
    @Serializable
    @SerialName("archive")
    data class Archive(
        val formatLabel: String = "Archive",
        val totalEntries: Int = 0,
        val truncated: Boolean = false,
        val entries: List<ArchiveEntryRowDto> = emptyList(),
    ) : FileViewerContentDto
}

@Immutable
@Serializable
data class FileViewerModelDto(
    val panelId: Long,
    val sourcePath: String = "",
    val isAttachment: Boolean = false,
    val content: FileViewerContentDto,
)

@Immutable
@Serializable
data class CustomStyleDto(
    val surface: String = "transparent",
    val ink: String = "default",
    val tone: String = "neutral",
    val fontSize: String = "md",
    val fontWeight: String = "regular",
    val mono: Boolean = false,
    val truncate: Boolean = false,
    val gapPx: Int = 0,
    val padXPx: Int = 0,
    val padYPx: Int = 0,
    val border: Boolean = false,
    val radiusPx: Int = 0,
    val flexWeight: Int? = null,
    val fillWidth: Boolean = false,
    val align: String = "start",
    val justify: String = "start",
)

@Immutable
@Serializable
data class CustomBarItemDto(
    val label: String,
    val value: Long,
    val detail: String? = null,
    val tone: String = "neutral",
)

@Immutable
@Serializable
data class CustomTabItemDto(
    val id: String,
    val label: String,
)

@Immutable
@Serializable
sealed interface CustomNodeKindDto {
    @Immutable
    @Serializable
    @SerialName("column")
    data object Column : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("row")
    data object Row : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("wrap")
    data object Wrap : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("card")
    data class Card(
        val onClick: Long? = null,
    ) : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("scroll")
    data class Scroll(
        val maxHeightPx: Int? = null,
    ) : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("divider")
    data object Divider : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("spacer")
    data class Spacer(
        val sizePx: Int,
    ) : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("text")
    data class Text(
        val text: String,
        val selectable: Boolean = true,
    ) : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("metric")
    data class Metric(
        val label: String,
        val value: String,
        val detail: String? = null,
        val tone: String = "neutral",
    ) : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("badge")
    data class Badge(
        val label: String,
        val tone: String = "neutral",
    ) : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("progress")
    data class Progress(
        val valuePermille: Int,
        val label: String? = null,
        val tone: String = "neutral",
    ) : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("barChart")
    data class BarChart(
        val items: List<CustomBarItemDto>,
        val maxValue: Long? = null,
    ) : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("sparkline")
    data class Sparkline(
        val values: List<Long>,
        val label: String? = null,
        val tone: String = "neutral",
    ) : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("spinner")
    data class Spinner(
        val label: String? = null,
    ) : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("button")
    data class Button(
        val label: String,
        val tone: String = "neutral",
        val disabled: Boolean = false,
        val onClick: Long,
    ) : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("toggle")
    data class Toggle(
        val label: String,
        val checked: Boolean,
        val disabled: Boolean = false,
        val onChange: Long,
    ) : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("tabs")
    data class Tabs(
        val items: List<CustomTabItemDto>,
        val activeId: String,
        val onSelect: Long,
    ) : CustomNodeKindDto

    @Immutable
    @Serializable
    @SerialName("input")
    data class Input(
        val inputId: String,
        val value: String,
        val placeholder: String = "",
        val multiline: Boolean = false,
        val onChange: Long? = null,
        val onSubmit: Long? = null,
    ) : CustomNodeKindDto
}

@Immutable
@Serializable
data class CustomUiNodeDto(
    val id: String? = null,
    val kind: CustomNodeKindDto,
    val style: CustomStyleDto = CustomStyleDto(),
    val children: List<CustomUiNodeDto> = emptyList(),
)

@Immutable
@Serializable
data class ContextPillRefDto(
    val kind: String,
    val arg: String,
    val title: String,
    val kindLabel: String,
)

@Immutable
@Serializable
data class FrozenContextPillDto(
    val kind: String,
    val arg: String,
    val title: String,
    val about: String,
    val renderedMarkdown: String,
    val sqlQueries: List<SqlQueryDto> = emptyList(),
)

@Immutable
@Serializable
data class PanelPickerOptionDto(
    val panelId: Long,
    val kind: String,
    val arg: String,
    val title: String,
    val kindLabel: String,
    val locationLabel: String,
    val alreadyAttached: Boolean = false,
)

@Immutable
@Serializable
data class ToolCallFieldDto(
    val key: String,
    val value: String,
)

@Immutable
@Serializable
data class ToolCallCardViewDto(
    val callId: String,
    val runId: String,
    val actionName: String,
    val summaryLabel: String,
    val inputFields: List<ToolCallFieldDto> = emptyList(),
    val inputJson: String,
    val outputPreview: String? = null,
    val status: String,
    val writes: Boolean = false,
    val expanded: Boolean = false,
    val allowEnabled: Boolean = true,
    val remoteDecisionNote: String? = null,
)

@Immutable
@Serializable
data class PanelApprovalCardDto(
    val chatId: String,
    val runId: String,
    val callId: String,
    val actionName: String,
    val summaryLabel: String,
    val originLabel: String,
    val promptPreview: String,
    val inputFields: List<ToolCallFieldDto> = emptyList(),
    val inputJson: String,
    val allowEnabled: Boolean = true,
)

@Immutable
@Serializable
data class ConversationTurnViewDto(
    val id: String,
    val isUser: Boolean,
    val text: String,
    val richBody: RichDocDto? = null,
    val contexts: List<FrozenContextPillDto> = emptyList(),
    val thinking: String? = null,
    val thinkingExpanded: Boolean = false,
    val serverSearches: List<String> = emptyList(),
    val calls: List<ToolCallCardViewDto> = emptyList(),
    val usageLabel: String? = null,
    val stopReasonLabel: String? = null,
    val createdLabel: String = "",
)

@Immutable
@Serializable
data class AgentStreamTailDto(
    val runId: String,
    val thinking: String = "",
    val text: String = "",
    val serverSearches: List<String> = emptyList(),
)

@Immutable
@Serializable
data class ConversationViewDto(
    val chatId: String? = null,
    val turns: List<ConversationTurnViewDto> = emptyList(),
    val streamTail: AgentStreamTailDto? = null,
    val streamRichBody: RichDocDto? = null,
    val errorBanner: String? = null,
    val apiKeyMissing: Boolean = false,
    val emptyHint: String = "",
    val activeRunIsRemote: Boolean = false,
    val activeOriginDeviceName: String? = null,
    val syncExcluded: Boolean = false,
)

@Immutable
@Serializable
data class ComposerViewDto(
    val text: String = "",
    val placeholder: String = "",
    val pills: List<ContextPillRefDto> = emptyList(),
    val modelId: String = "claude-opus-5-5",
    val modelLabel: String = "Opus 5.5",
    val modelOptions: List<SelectOptionDto> = emptyList(),
    val modelLocked: Boolean = false,
    val pickerOpen: Boolean = false,
    val pickerQuery: String = "",
    val pickerSelected: Int = 0,
    val pickerOptions: List<PanelPickerOptionDto> = emptyList(),
    val busy: Boolean = false,
)

@Immutable
@Serializable
data class InlineStatDto(
    val label: String,
    val value: String,
    val tone: String,
)

@Immutable
@Serializable
data class NavTargetDto(
    val kind: String,
    val arg: String,
    val label: String,
)

@Immutable
@Serializable
data class MetaEntryDto(
    val key: String,
    val value: String,
    val link: NavTargetDto? = null,
)

@Immutable
@Serializable
data class TextBlockDto(
    val kind: String,
    val language: String? = null,
    val caption: String? = null,
    val tone: String? = null,
    val content: String,
)

@Immutable
@Serializable
data class AttachmentChipDto(
    val id: String,
    val filename: String,
    val mimeType: String,
    val sizeBytes: Long,
    val downloaded: Boolean = false,
    val localPath: String? = null,
    val removable: Boolean = false,
)

@Immutable
@Serializable
data class SelectOptionDto(
    val value: String,
    val label: String,
    val detail: String? = null,
)

@Immutable
@Serializable
sealed interface FormFieldDto {
    @Immutable
    @Serializable
    @SerialName("select")
    data class Select(
        val id: String,
        val label: String,
        val selectedValue: String,
        val options: List<SelectOptionDto> = emptyList(),
    ) : FormFieldDto

    @Immutable
    @Serializable
    @SerialName("textLine")
    data class TextLine(
        val id: String,
        val label: String,
        val value: String,
        val placeholder: String,
        val secret: Boolean = false,
        val readOnly: Boolean = false,
        val suggestions: List<String> = emptyList(),
    ) : FormFieldDto

    @Immutable
    @Serializable
    @SerialName("attachmentList")
    data class AttachmentList(
        val id: String,
        val label: String,
        val items: List<AttachmentChipDto> = emptyList(),
        val canAdd: Boolean = false,
    ) : FormFieldDto

    @Immutable
    @Serializable
    @SerialName("toggle")
    data class Toggle(
        val id: String,
        val label: String,
        val checked: Boolean = false,
        val detail: String? = null,
        val readOnly: Boolean = false,
    ) : FormFieldDto
}

@Immutable
@Serializable
data class BarSegmentDto(
    val value: Int,
    val color: Long,
)

@Immutable
@Serializable
data class BarChartColumnDto(
    val label: String = "",
    val segments: List<BarSegmentDto> = emptyList(),
)

@Immutable
@Serializable
sealed interface InlineSpanDto {
    @Immutable
    @Serializable
    @SerialName("text")
    data class Text(
        val text: String,
        val bold: Boolean = false,
        val italic: Boolean = false,
        val underline: Boolean = false,
        val strike: Boolean = false,
        val code: Boolean = false,
        val color: Long? = null,
        val link: String? = null,
    ) : InlineSpanDto

    @Immutable
    @Serializable
    @SerialName("inlineImage")
    data class InlineImage(
        val hash: String,
        val sourceUrl: String? = null,
        val localPath: String? = null,
        val alt: String = "",
        val width: Int = 0,
        val height: Int = 0,
        val link: String? = null,
        val failed: Boolean = false,
    ) : InlineSpanDto

    @Immutable
    @Serializable
    @SerialName("swatch")
    data class Swatch(
        val color: Long,
    ) : InlineSpanDto

    @Immutable
    @Serializable
    @SerialName("badge")
    data class Badge(
        val text: String,
        val bg: Long,
        val color: Long? = null,
    ) : InlineSpanDto

    @Immutable
    @Serializable
    @SerialName("lineBreak")
    data object LineBreak : InlineSpanDto
}

@Immutable
@Serializable
sealed interface DocBlockDto {
    @Immutable
    @Serializable
    @SerialName("paragraph")
    data class Paragraph(
        val align: String = "left",
        val truncate: Boolean = false,
        val spans: List<InlineSpanDto> = emptyList(),
    ) : DocBlockDto

    @Immutable
    @Serializable
    @SerialName("heading")
    data class Heading(
        val level: Int,
        val align: String = "left",
        val spans: List<InlineSpanDto> = emptyList(),
    ) : DocBlockDto

    @Immutable
    @Serializable
    @SerialName("quote")
    data class Quote(
        val toggleId: String,
        val collapsedLabel: String? = null,
        val expanded: Boolean = false,
        val blocks: List<DocBlockDto> = emptyList(),
    ) : DocBlockDto

    @Immutable
    @Serializable
    @SerialName("list")
    data class ListBlock(
        val ordered: Boolean,
        val items: List<List<DocBlockDto>> = emptyList(),
    ) : DocBlockDto

    @Immutable
    @Serializable
    @SerialName("codeBlock")
    data class CodeBlock(
        val text: String,
    ) : DocBlockDto

    @Immutable
    @Serializable
    @SerialName("rule")
    data object Rule : DocBlockDto

    @Immutable
    @Serializable
    @SerialName("image")
    data class Image(
        val hash: String,
        val sourceUrl: String? = null,
        val localPath: String? = null,
        val alt: String = "",
        val width: Int? = null,
        val height: Int? = null,
        val link: String? = null,
        val align: String = "left",
        val isAvatar: Boolean = false,
        val failed: Boolean = false,
    ) : DocBlockDto

    @Immutable
    @Serializable
    @SerialName("table")
    data class Table(
        val headers: List<List<InlineSpanDto>> = emptyList(),
        val rows: List<List<List<InlineSpanDto>>> = emptyList(),
        val colAligns: List<String> = emptyList(),
    ) : DocBlockDto

    @Immutable
    @Serializable
    @SerialName("card")
    data class Card(
        val bg: Long? = null,
        val fg: Long? = null,
        val border: Long? = null,
        val paddingPx: Int = 12,
        val radiusPx: Int = 0,
        val maxWidthPx: Int? = null,
        val align: String = "left",
        val blocks: List<DocBlockDto> = emptyList(),
    ) : DocBlockDto

    @Immutable
    @Serializable
    @SerialName("columns")
    data class Columns(
        val cols: List<List<DocBlockDto>> = emptyList(),
    ) : DocBlockDto

    @Immutable
    @Serializable
    @SerialName("buttonLink")
    data class ButtonLink(
        val label: String,
        val href: String,
        val bg: Long? = null,
        val fg: Long? = null,
        val align: String = "left",
        val fullWidth: Boolean = false,
    ) : DocBlockDto

    @Immutable
    @Serializable
    @SerialName("media")
    data class Media(
        val mediaId: String,
        val kind: String,
        val srcUrl: String,
        val mimeType: String? = null,
        val posterHash: String? = null,
        val posterUrl: String? = null,
        val posterLocalPath: String? = null,
        val width: Int? = null,
        val height: Int? = null,
        val autoplay: Boolean = false,
        val muted: Boolean = false,
        val looping: Boolean = false,
        val fallbackLabel: String = "Open media ↗",
    ) : DocBlockDto

    @Immutable
    @Serializable
    @SerialName("barChart")
    data class BarChart(
        val bars: List<BarChartColumnDto> = emptyList(),
        val maxHeightPx: Int = 110,
    ) : DocBlockDto

    @Immutable
    @Serializable
    @SerialName("segmentedBar")
    data class SegmentedBar(
        val segments: List<BarSegmentDto> = emptyList(),
        val heightPx: Int = 12,
    ) : DocBlockDto
}

@Immutable
@Serializable
data class RichDocDto(
    val mode: String = "original",
    val fallbackNote: String? = null,
    val blocks: List<DocBlockDto> = emptyList(),
)

@Immutable
@Serializable
data class FeedEntryDto(
    val id: String,
    val author: String,
    val role: String? = null,
    val timestamp: String,
    val body: String,
    val emphasized: Boolean,
    val richBody: RichDocDto? = null,
    val collapsed: Boolean = false,
    val previewSnippet: String = "",
    val recipientsSummary: String? = null,
    val attachments: List<AttachmentChipDto> = emptyList(),
    val isDraft: Boolean = false,
    val draftStatus: String? = null,
    val draftTarget: NavTargetDto? = null,
)

@Immutable
@Serializable
data class AutocompleteDto(
    val display: String,
    val detail: String,
    val insertText: String,
)

@Immutable
@Serializable
data class ProjectedRowDto(
    val key: String,
    val title: String,
    val subtitle: String,
    val meta: String,
    val badgeLabel: String? = null,
    val badgeTone: String? = null,
    val unread: Boolean,
    val starred: Boolean,
    val checked: Boolean? = null,
    val cells: List<String> = emptyList(),
    val cellNulls: List<Boolean> = emptyList(),
    val hasTarget: Boolean,
    val isCursor: Boolean,
    val isMarked: Boolean,
    val isRetained: Boolean,
    val sectionHeader: String? = null,
)

@Immutable
@Serializable
data class TimeGridDayColDto(
    val date: String,
    val weekdayShort: String,
    val dayNum: String,
    val isToday: Boolean,
    val isWeekend: Boolean,
    val isSelected: Boolean,
)

@Immutable
@Serializable
data class TimeGridAllDayItemDto(
    val eventId: String,
    val title: String,
    val calendarLabel: String,
    val startCol: Int,
    val spanCols: Int,
    val rowSlot: Int,
    val isSelected: Boolean,
    val needsReply: Boolean,
    val declined: Boolean,
    val readOnly: Boolean,
)

@Immutable
@Serializable
data class TimeGridBlockDto(
    val eventId: String,
    val title: String,
    val timeLabel: String,
    val calendarLabel: String,
    val videoProvider: String? = null,
    val col: Int,
    val startMin: Int,
    val endMin: Int,
    val lane: Int,
    val laneCount: Int,
    val isSelected: Boolean,
    val isPrimaryCal: Boolean,
    val isTransparent: Boolean,
    val needsReply: Boolean,
    val declined: Boolean,
    val readOnly: Boolean,
    val canDrag: Boolean,
    val isRecurring: Boolean,
    val isDraft: Boolean = false,
)

@Immutable
@Serializable
data class TimeGridModelDto(
    val days: List<TimeGridDayColDto> = emptyList(),
    val allDayItems: List<TimeGridAllDayItemDto> = emptyList(),
    val allDayOverflow: Int = 0,
    val allDayExpanded: Boolean = false,
    val blocks: List<TimeGridBlockDto> = emptyList(),
    val nowCol: Int? = null,
    val nowMin: Int? = null,
    val displayZone: String = "UTC",
    val filterText: String = "",
    val filterFocused: Boolean = false,
    val filterErrors: List<String> = emptyList(),
    val dayCountLabel: String = "",
    val statusLine: String = "",
    val loading: Boolean = false,
)

@Immutable
@Serializable
data class MonthEventChipDto(
    val eventId: String,
    val title: String,
    val timePrefix: String,
    val isSelected: Boolean,
    val isPrimaryCal: Boolean,
    val needsReply: Boolean,
    val declined: Boolean,
)

@Immutable
@Serializable
data class MonthDayCellDto(
    val date: String,
    val dayNum: Int,
    val inMonth: Boolean,
    val isToday: Boolean,
    val isWeekend: Boolean,
    val isSelected: Boolean,
    val events: List<MonthEventChipDto> = emptyList(),
    val overflowCount: Int = 0,
)

@Immutable
@Serializable
data class MonthGridModelDto(
    val year: Int,
    val month: Int,
    val monthLabel: String,
    val cells: List<MonthDayCellDto> = emptyList(),
    val filterText: String = "",
    val filterFocused: Boolean = false,
    val filterErrors: List<String> = emptyList(),
    val statusLine: String = "",
    val loading: Boolean = false,
)

@Immutable
@Serializable
data class TrackBusyBlockDto(
    val startMin: Int,
    val endMin: Int,
    val title: String,
    val timeLabel: String,
    val location: String,
    val calendarLabel: String,
    val isPrivate: Boolean,
)

@Immutable
@Serializable
data class AvailabilityTrackDto(
    val id: String,
    val label: String,
    val detail: String,
    val coverage: String,
    val optional: Boolean = false,
    val busy: List<TrackBusyBlockDto> = emptyList(),
)

@Immutable
@Serializable
data class SuggestedTimeSlotDto(
    val startMin: Int,
    val endMin: Int,
    val label: String,
    val allChecked: Boolean,
    val isSelected: Boolean,
)

@Immutable
@Serializable
data class TimeTracksModelDto(
    val date: String,
    val windowStartMin: Int,
    val windowEndMin: Int,
    val selectedStartMin: Int,
    val durationMins: Int,
    val displayZone: String,
    val coverageSummary: String,
    val overlapWarnings: List<String> = emptyList(),
    val stale: Boolean = false,
    val loading: Boolean = false,
    val tracks: List<AvailabilityTrackDto> = emptyList(),
    val suggestions: List<SuggestedTimeSlotDto> = emptyList(),
)

@Immutable
@Serializable
data class ListViewModelDto(
    val id: String,
    val placeholder: String,
    val columns: List<String> = emptyList(),
    val columnWeights: List<Int> = emptyList(),
    val filterText: String,
    val filterFocused: Boolean,
    val filterErrors: List<String> = emptyList(),
    val autocomplete: List<AutocompleteDto> = emptyList(),
    val autocompleteSelected: Int = 0,
    val totalCount: Int,
    val matchedCount: Int,
    val markedCount: Int,
    val rows: List<ProjectedRowDto>,
    val hiddenMarked: List<ProjectedRowDto> = emptyList(),
    val availableTags: List<String> = emptyList(),
)

@Immutable
@Serializable
data class PanelActionDto(
    val id: String,
    val label: String,
    val tone: String,
    val enabled: Boolean,
)

@Immutable
@Serializable
data class GlobalAlertDto(
    val id: Long,
    val message: String,
    val tone: String,
    val actionLabel: String,
)

@Immutable
@Serializable
data class FooterSnapshotDto(
    val focusedActions: List<PanelActionDto> = emptyList(),
    val hasPreview: Boolean = false,
    val previewActions: List<PanelActionDto> = emptyList(),
    val globalAlerts: List<GlobalAlertDto> = emptyList(),
)

@Immutable
@Serializable
data class ExistingMatchDto(
    val panelId: Long,
    val locusId: Long,
    val locusIndex: Int,
    val inSidebar: Boolean,
    val descendantCount: Int,
)

@Immutable
@Serializable
data class LauncherItemDto(
    val kind: String,
    val arg: String,
    val title: String,
    val kindLabel: String,
    val subtitle: String,
    val existing: ExistingMatchDto? = null,
)

@Immutable
@Serializable
data class SqlQueryDto(
    val name: String,
    val sql: String,
    val rowsReturned: Int,
)

@Immutable
@Serializable
data class PanelContextDto(
    val panelId: Long,
    val sourceLabel: String = "PANEL CONTEXT",
    val isFrozen: Boolean = false,
    val canJumpToPanel: Boolean = false,
    val identity: String,
    val kindLabel: String,
    val title: String,
    val about: String,
    val widthUnits: Int,
    val parentTitle: String? = null,
    val childTitle: String? = null,
    val childIsPreview: Boolean = false,
    val sqlQueries: List<SqlQueryDto> = emptyList(),
    val markdown: String,
)

@Immutable
@Serializable
data class NavEntryDto(
    val seq: Long,
    val kindLabel: String,
    val locusIndex: Int,
    val panelId: Long,
    val title: String,
)

@Immutable
@Serializable
data class EffectDto(
    val kind: String,
    val label: String,
    val text: String? = null,
    val extra: String? = null,
)

// =============================================================================
// Strongly Typed Command Contract (1:1 with `crates/android-jni/src/command.rs`)
// =============================================================================

@Serializable
internal sealed interface CoreCommand {
    @Serializable
    @SerialName("tapListRow")
    data class TapListRow(
        val panelId: Long,
        val rowKey: String,
        val openFocused: Boolean,
        val listId: String? = null,
        val generation: Long? = null,
    ) : CoreCommand

    @Serializable
    @SerialName("toggleListMark")
    data class ToggleListMark(
        val panelId: Long,
        val rowKey: String,
        val listId: String? = null,
        val generation: Long? = null,
    ) : CoreCommand

    @Serializable
    @SerialName("setListFilter")
    data class SetListFilter(
        val panelId: Long,
        val text: String,
        val listId: String? = null,
        val generation: Long? = null,
    ) : CoreCommand

    @Serializable
    @SerialName("focusListFilter")
    data class FocusListFilter(
        val panelId: Long,
        val focused: Boolean,
        val listId: String? = null,
        val generation: Long? = null,
    ) : CoreCommand

    @Serializable
    @SerialName("clearListFilter")
    data class ClearListFilter(
        val panelId: Long,
        val listId: String? = null,
        val generation: Long? = null,
    ) : CoreCommand

    @Serializable
    @SerialName("insertListTag")
    data class InsertListTag(
        val panelId: Long,
        val tag: String,
        val listId: String? = null,
        val generation: Long? = null,
    ) : CoreCommand

    @Serializable
    @SerialName("applyAutocomplete")
    data class ApplyAutocomplete(
        val panelId: Long,
        val index: Int,
        val listId: String? = null,
        val generation: Long? = null,
    ) : CoreCommand

    @Serializable
    @SerialName("clearListMarks")
    data class ClearListMarks(
        val panelId: Long,
        val listId: String? = null,
        val generation: Long? = null,
    ) : CoreCommand

    @Serializable
    @SerialName("runPanelAction")
    data class RunPanelAction(val panelId: Long, val actionId: String) : CoreCommand

    @Serializable
    @SerialName("openNavTarget")
    data class OpenNavTarget(
        val panelId: Long,
        val kind: String,
        val arg: String,
        val label: String,
        val asPreview: Boolean,
    ) : CoreCommand

    @Serializable
    @SerialName("focusPanel")
    data class FocusPanel(val panelId: Long) : CoreCommand

    @Serializable
    @SerialName("focusMainIndex")
    data class FocusMainIndex(val index: Int) : CoreCommand

    @Serializable
    @SerialName("focusSidebarRegion")
    data object FocusSidebarRegion : CoreCommand

    @Serializable
    @SerialName("setSidebarOpen")
    data class SetSidebarOpen(val open: Boolean, val focus: Boolean = false) : CoreCommand

    @Serializable
    @SerialName("selectSidebarHierarchy")
    data class SelectSidebarHierarchy(val index: Int) : CoreCommand

    @Serializable
    @SerialName("sidebarBack")
    data object SidebarBack : CoreCommand

    @Serializable
    @SerialName("sidebarForward")
    data object SidebarForward : CoreCommand

    @Serializable
    @SerialName("focusSidebarDepth")
    data class FocusSidebarDepth(val index: Int) : CoreCommand

    @Serializable
    @SerialName("moveFocusedToSidebar")
    data object MoveFocusedToSidebar : CoreCommand

    @Serializable
    @SerialName("moveSidebarToMain")
    data object MoveSidebarToMain : CoreCommand

    @Serializable
    @SerialName("extractFocusedToNewLocus")
    data object ExtractFocusedToNewLocus : CoreCommand

    @Serializable
    @SerialName("closePanel")
    data class ClosePanel(val panelId: Long) : CoreCommand

    @Serializable
    @SerialName("relocatePanel")
    data class RelocatePanel(
        val panelId: Long,
        val destination: String,
        val targetLocusId: Long? = null,
    ) : CoreCommand

    @Serializable
    @SerialName("toggleOverview")
    data object ToggleOverview : CoreCommand

    @Serializable
    @SerialName("setOverviewOpen")
    data class SetOverviewOpen(val open: Boolean) : CoreCommand

    @Serializable
    @SerialName("toggleFullscreen")
    data object ToggleFullscreen : CoreCommand

    @Serializable
    @SerialName("togglePanelFullscreen")
    data class TogglePanelFullscreen(val panelId: Long) : CoreCommand

    @Serializable
    @SerialName("exitFullscreen")
    data object ExitFullscreen : CoreCommand

    @Serializable
    @SerialName("switchLocusIndex")
    data class SwitchLocusIndex(val index: Int) : CoreCommand

    @Serializable
    @SerialName("switchLocusById")
    data class SwitchLocusById(val locusId: Long) : CoreCommand

    @Serializable
    @SerialName("switchToRecentLocus")
    data object SwitchToRecentLocus : CoreCommand

    @Serializable
    @SerialName("stepActiveLocus")
    data class StepActiveLocus(val forward: Boolean) : CoreCommand

    @Serializable
    @SerialName("setOverlay")
    data class SetOverlay(val mode: String) : CoreCommand

    @Serializable
    @SerialName("setLauncherQuery")
    data class SetLauncherQuery(val query: String) : CoreCommand

    @Serializable
    @SerialName("launchTemplate")
    data class LaunchTemplate(
        val kind: String,
        val arg: String,
        val destination: String,
        val focusSidebar: Boolean = true,
    ) : CoreCommand

    @Serializable
    @SerialName("switchExistingPanel")
    data class SwitchExistingPanel(val panelId: Long) : CoreCommand

    @Serializable
    @SerialName("moveExistingToSidebar")
    data class MoveExistingToSidebar(val panelId: Long) : CoreCommand

    @Serializable
    @SerialName("extractExistingToNewLocus")
    data class ExtractExistingToNewLocus(val panelId: Long) : CoreCommand

    @Serializable
    @SerialName("editPanelText")
    data class EditPanelText(
        val panelId: Long,
        val text: String,
        val selectionStart: Int? = null,
        val selectionEnd: Int? = null,
        val beforeSelectionStart: Int? = null,
        val beforeSelectionEnd: Int? = null,
    ) : CoreCommand

    @Serializable
    @SerialName("localUndoPanel")
    data class LocalUndoPanel(val panelId: Long) : CoreCommand

    @Serializable
    @SerialName("localRedoPanel")
    data class LocalRedoPanel(val panelId: Long) : CoreCommand

    @Serializable
    @SerialName("copyFocusedContext")
    data object CopyFocusedContext : CoreCommand

    @Serializable
    @SerialName("copyPanelContext")
    data class CopyPanelContext(val panelId: Long) : CoreCommand

    @Serializable
    @SerialName("copyText")
    data class CopyText(val text: String) : CoreCommand

    @Serializable
    @SerialName("navBack")
    data object NavBack : CoreCommand

    @Serializable
    @SerialName("navForward")
    data object NavForward : CoreCommand

    @Serializable
    @SerialName("navJumpTo")
    data class NavJumpTo(val index: Int) : CoreCommand

    @Serializable
    @SerialName("triggerGlobalAlert")
    data class TriggerGlobalAlert(val alertId: Long) : CoreCommand

    @Serializable
    @SerialName("dismissGlobalAlert")
    data class DismissGlobalAlert(val alertId: Long) : CoreCommand

    @Serializable
    @SerialName("openEffects")
    data class OpenEffects(val inSidebar: Boolean) : CoreCommand

    @Serializable
    @SerialName("simulateSyncError")
    data object SimulateSyncError : CoreCommand

    @Serializable
    @SerialName("setFormField")
    data class SetFormField(val panelId: Long, val fieldId: String, val value: String) : CoreCommand

    @Serializable
    @SerialName("selectFormOption")
    data class SelectFormOption(val panelId: Long, val fieldId: String, val value: String) : CoreCommand

    @Serializable
    @SerialName("removeDraftAttachment")
    data class RemoveDraftAttachment(val panelId: Long, val attachmentId: String) : CoreCommand

    @Serializable
    @SerialName("addDraftAttachment")
    data class AddDraftAttachment(
        val panelId: Long,
        val draftId: String,
        val filename: String,
        val mimeType: String,
        val sizeBytes: Long,
        val localPath: String,
    ) : CoreCommand

    @Serializable
    @SerialName("toggleFeedEntry")
    data class ToggleFeedEntry(val panelId: Long, val messageId: String) : CoreCommand

    @Serializable
    @SerialName("toggleRichQuote")
    data class ToggleRichQuote(val panelId: Long, val quoteKey: String) : CoreCommand

    @Serializable
    @SerialName("openExternalUrl")
    data class OpenExternalUrl(val url: String, val panelId: Long? = null) : CoreCommand

    @Serializable
    @SerialName("clickAttachment")
    data class ClickAttachment(val panelId: Long, val messageId: String, val attachmentId: String) : CoreCommand

    @Serializable
    @SerialName("openMailtoUri")
    data class OpenMailtoUri(val uri: String) : CoreCommand

    @Serializable
    @SerialName("completeGmailOAuth")
    data class CompleteGmailOAuth(val code: String, val state: String) : CoreCommand

    @Serializable
    @SerialName("pollMailEvents")
    data object PollMailEvents : CoreCommand

    @Serializable
    @SerialName("setWindowActive")
    data class SetWindowActive(val active: Boolean) : CoreCommand

    @Serializable
    @SerialName("tick")
    data class Tick(val nowMs: Long? = null, val windowActive: Boolean = true) : CoreCommand

    @Serializable
    @SerialName("startAgentChatWithFocusedPanel")
    data object StartAgentChatWithFocusedPanel : CoreCommand

    @Serializable
    @SerialName("startAgentChatWithPanel")
    data class StartAgentChatWithPanel(val panelId: Long) : CoreCommand

    @Serializable
    @SerialName("pastePanelContext")
    data class PastePanelContext(
        val panelId: Long,
        val text: String,
        val appendIfNotContext: Boolean = true,
    ) : CoreCommand

    @Serializable
    @SerialName("removeComposerPill")
    data class RemoveComposerPill(val panelId: Long, val index: Int) : CoreCommand

    @Serializable
    @SerialName("toggleComposerPicker")
    data class ToggleComposerPicker(val panelId: Long, val open: Boolean? = null) : CoreCommand

    @Serializable
    @SerialName("setComposerPickerQuery")
    data class SetComposerPickerQuery(val panelId: Long, val query: String) : CoreCommand

    @Serializable
    @SerialName("confirmComposerPicker")
    data class ConfirmComposerPicker(val panelId: Long, val index: Int? = null) : CoreCommand

    @Serializable
    @SerialName("selectAgentModel")
    data class SelectAgentModel(val panelId: Long, val modelId: String) : CoreCommand

    @Serializable
    @SerialName("sendAgentComposer")
    data class SendAgentComposer(val panelId: Long) : CoreCommand

    @Serializable
    @SerialName("toggleAgentThinking")
    data class ToggleAgentThinking(val panelId: Long, val turnId: String) : CoreCommand

    @Serializable
    @SerialName("toggleAgentCall")
    data class ToggleAgentCall(val panelId: Long, val callId: String) : CoreCommand

    @Serializable
    @SerialName("resolveAgentApproval")
    data class ResolveAgentApproval(
        val chatId: String,
        val runId: String,
        val callId: String,
        val allow: Boolean,
    ) : CoreCommand

    @Serializable
    @SerialName("inspectLivePill")
    data class InspectLivePill(val kind: String, val arg: String) : CoreCommand

    @Serializable
    @SerialName("inspectFrozenPill")
    data class InspectFrozenPill(
        val kind: String,
        val arg: String,
        val title: String,
        val about: String,
        val renderedMarkdown: String,
    ) : CoreCommand

    @Serializable
    @SerialName("jumpToInspectedPanel")
    data object JumpToInspectedPanel : CoreCommand

    @Serializable
    @SerialName("copyInspectedContext")
    data object CopyInspectedContext : CoreCommand

    @Serializable
    @SerialName("customPanelEvent")
    data class CustomPanelEvent(
        val panelId: Long,
        val generation: Long = 0L,
        val callbackId: Long,
        val payloadJson: String,
    ) : CoreCommand

    @Serializable
    @SerialName("setCustomPanelInput")
    data class SetCustomPanelInput(
        val panelId: Long,
        val generation: Long = 0L,
        val inputId: String,
        val value: String,
        val onChange: Long? = null,
    ) : CoreCommand

    @Serializable
    @SerialName("submitCustomPanelInput")
    data class SubmitCustomPanelInput(
        val panelId: Long,
        val generation: Long = 0L,
        val inputId: String,
    ) : CoreCommand

    @Serializable
    @SerialName("setViewportPosture")
    data class SetViewportPosture(
        val posture: String,
    ) : CoreCommand

    @Serializable
    @SerialName("toggleFormField")
    data class ToggleFormField(
        val panelId: Long,
        val fieldId: String,
    ) : CoreCommand

    @Serializable
    @SerialName("calendarSelectEvent")
    data class CalendarSelectEvent(
        val panelId: Long,
        val eventId: String,
        val promote: Boolean = false,
    ) : CoreCommand

    @Serializable
    @SerialName("calendarSelectDate")
    data class CalendarSelectDate(
        val panelId: Long,
        val date: String,
        val openAgenda: Boolean = false,
    ) : CoreCommand

    @Serializable
    @SerialName("calendarStepCursor")
    data class CalendarStepCursor(
        val panelId: Long,
        val delta: Int,
    ) : CoreCommand

    @Serializable
    @SerialName("calendarGridDragCreate")
    data class CalendarGridDragCreate(
        val panelId: Long,
        val date: String,
        val startMin: Int,
        val endMin: Int,
    ) : CoreCommand

    @Serializable
    @SerialName("calendarGridDragReschedule")
    data class CalendarGridDragReschedule(
        val panelId: Long,
        val eventId: String,
        val newDate: String,
        val newStartMin: Int,
        val newEndMin: Int,
    ) : CoreCommand

    @Serializable
    @SerialName("calendarSetFilter")
    data class CalendarSetFilter(
        val panelId: Long,
        val text: String,
    ) : CoreCommand

    @Serializable
    @SerialName("calendarTracksSelectSlot")
    data class CalendarTracksSelectSlot(
        val panelId: Long,
        val startMin: Int,
    ) : CoreCommand

    @Serializable
    @SerialName("filesNavigateCrumb")
    data class FilesNavigateCrumb(
        val panelId: Long,
        val path: String,
    ) : CoreCommand

    @Serializable
    @SerialName("filesSetPathBarInput")
    data class FilesSetPathBarInput(
        val panelId: Long,
        val input: String,
    ) : CoreCommand

    @Serializable
    @SerialName("filesStepPathCompletion")
    data class FilesStepPathCompletion(
        val panelId: Long,
        val delta: Int,
    ) : CoreCommand

    @Serializable
    @SerialName("filesAcceptPathCompletion")
    data class FilesAcceptPathCompletion(
        val panelId: Long,
        val index: Int? = null,
    ) : CoreCommand

    @Serializable
    @SerialName("filesSubmitPathBar")
    data class FilesSubmitPathBar(
        val panelId: Long,
    ) : CoreCommand

    @Serializable
    @SerialName("filesCancelPathBar")
    data class FilesCancelPathBar(
        val panelId: Long,
    ) : CoreCommand

    @Serializable
    @SerialName("filesSetPdfPage")
    data class FilesSetPdfPage(
        val panelId: Long,
        val page: Int,
    ) : CoreCommand

    @Serializable
    @SerialName("filesSyncPdfVisiblePage")
    data class FilesSyncPdfVisiblePage(
        val panelId: Long,
        val page: Int,
    ) : CoreCommand

    @Serializable
    @SerialName("filesPauseMediaOffscreen")
    data class FilesPauseMediaOffscreen(
        val panelId: Long,
    ) : CoreCommand

    @Serializable
    @SerialName("filesSeekMedia")
    data class FilesSeekMedia(
        val panelId: Long,
        val positionMs: Long,
    ) : CoreCommand

    @Serializable
    @SerialName("filesMediaProgress")
    data class FilesMediaProgress(
        val panelId: Long,
        val playing: Boolean,
        val positionMs: Long,
        val durationMs: Long? = null,
        val aspectW: Int? = null,
        val aspectH: Int? = null,
        val error: String? = null,
    ) : CoreCommand

    @Serializable
    @SerialName("filesStoragePermissionChanged")
    data class FilesStoragePermissionChanged(
        val granted: Boolean,
    ) : CoreCommand

    @Serializable
    @SerialName("filesDropPaths")
    data class FilesDropPaths(
        val panelId: Long,
        val paths: List<String>,
    ) : CoreCommand

    @Serializable
    @SerialName("saveWorkspaceState")
    data class SaveWorkspaceState(
        val panelScrolls: Map<String, HostPanelScrollInputDto> = emptyMap(),
        val locusCameraDp: Map<String, Float> = emptyMap(),
        val editorCursors: Map<String, List<Int>> = emptyMap(),
    ) : CoreCommand

    @Serializable
    @SerialName("consumeRestoredScroll")
    data class ConsumeRestoredScroll(
        val panelId: Long,
        val body: Boolean = false,
        val listId: String? = null,
    ) : CoreCommand
}

@Serializable
data class HostListScrollInputDto(
    val offsetYDp: Float = 0f,
    val firstItemIndex: Int = 0,
    val firstItemOffsetDp: Float = 0f,
)

@Serializable
data class HostPanelScrollInputDto(
    val bodyYDp: Float = 0f,
    val bodyMeasured: Boolean = false,
    val atBottom: Boolean? = null,
    val lists: Map<String, HostListScrollInputDto> = emptyMap(),
)

@Serializable
private data class FilesMediaControlPayload(
    val panelId: Long = 0L,
    val mediaId: Long = 0L,
    val localPath: String = "",
    val playing: Boolean = false,
    val seekMs: Long? = null,
    val release: Boolean = false,
)

// =============================================================================
// Reactive Store wrapping Rust CoreBridge + Android Mail / OS Effects
// =============================================================================

@Immutable
internal data class CopiedCodeBlockState(
    val blockId: String,
    val text: String,
    val gen: Long,
) {
    fun matches(blockId: String, text: String): Boolean =
        this.blockId == blockId && this.text == text
}

internal class CopiedCodeBlockTracker {
    var current: CopiedCodeBlockState? = null
        private set
    private var gen: Long = 0L

    fun markCopied(blockId: String, text: String): Long {
        gen += 1L
        current = CopiedCodeBlockState(blockId = blockId, text = text, gen = gen)
        return gen
    }

    fun clearIfGenMatches(expectedGen: Long): Boolean {
        val cur = current ?: return false
        if (cur.gen != expectedGen) return false
        current = null
        return true
    }
}

class CoreStore(
    private val appContext: Context,
    private val onPickAttachmentRequest: (panelId: Long, draftId: String) -> Unit = { _, _ -> },
    private val onLaunchOAuthUrl: (url: String) -> Unit = { url ->
        MailPlatformBridge.openOAuthUrl(appContext, url)
    },
    private val onRequestStoragePermission: () -> Unit = {
        FilesPlatformBridge.launchAllFilesAccessSettings(appContext)
    },
) {
    private val credsBridge = AndroidCredentialBridge(appContext)
    private var lastMailWakeSeq: Long = -1L
    private var nextTimerAtElapsedMs: Long? = null
    val mediaCoordinator: MediaPlaybackCoordinator = MediaPlaybackCoordinator(appContext = appContext)

    fun setMediaForeground(foreground: Boolean) {
        mediaCoordinator.setForeground(foreground)
    }

    fun pauseMedia() {
        mediaCoordinator.pauseAll()
    }

    fun releaseMedia() {
        mediaCoordinator.releaseAll()
    }

    val filesMediaCoordinator: AndroidMediaCoordinator = AndroidMediaCoordinator { upd ->
        filesMediaProgress(
            panelId = upd.panelId,
            playing = upd.playing,
            positionMs = upd.positionMs,
            durationMs = upd.durationMs,
            aspectW = upd.aspectW,
            aspectH = upd.aspectH,
            error = upd.error,
        )
    }

    private val _windowActive = mutableStateOf(true)
    val windowActiveState: State<Boolean> = _windowActive

    private val _snapshot = mutableStateOf(AppSnapshot())
    val snapshot: State<AppSnapshot> = _snapshot

    private val mainHandler = Handler(Looper.getMainLooper())
    private val copiedCodeTracker = CopiedCodeBlockTracker()
    private val _copiedCodeBlock = mutableStateOf<CopiedCodeBlockState?>(null)
    internal val copiedCodeBlock: State<CopiedCodeBlockState?> = _copiedCodeBlock
    private var clearCopiedCodeRunnable: Runnable? = null

    init {
        val dataDir = java.io.File(appContext.filesDir, "mail").apply { mkdirs() }.absolutePath
        val raw = runCatching { CoreBridge.nativeInitWorkspace(dataDir) }
            .onFailure { Log.e(TAG, "nativeInitWorkspace failed", it) }
            .getOrNull()
        val initial = decodeSnapshot(raw, currentRevision = 0L)
        if (initial != null) {
            commitSnapshot(initial)
        }
    }

    private fun commitSnapshot(next: AppSnapshot) {
        _snapshot.value = next
        // Atomically track the exact wake sequence drained by this snapshot (sampled BEFORE
        // `drain_events()` in Rust), so any wake emitted in the drain-to-commit gap stays pending.
        lastMailWakeSeq = next.mailWakeSeq
        nextTimerAtElapsedMs = next.nextTimerDelayMs?.let { delayMs ->
            SystemClock.elapsedRealtime() + delayMs.coerceAtLeast(0L)
        }
        mediaCoordinator.reconcileSnapshot(next)
        flushEffectsSafely(next.pendingEffects)
    }

    suspend fun initMailEngineAsync() {
        val raw = withContext(Dispatchers.IO) {
            // Ask Android StorageManager/vold to provision our app-sandboxed external files dir
            // once at startup so Rust FilesEngine has a verified secondary durable backup base.
            runCatching { appContext.getExternalFilesDir(null) }
            val dataDir = java.io.File(appContext.filesDir, "mail").apply { mkdirs() }.absolutePath
            val cacheDir = java.io.File(appContext.cacheDir, "mail").apply { mkdirs() }.absolutePath
            runCatching {
                CoreBridge.nativeInitMail(dataDir, cacheDir, null, credsBridge)
            }.onFailure { err ->
                Log.e(TAG, "nativeInitMail failed", err)
            }.getOrNull()
        }
        val next = decodeSnapshot(raw, currentRevision = _snapshot.value.revision) ?: return
        commitSnapshot(next)
    }

    fun setWindowActive(active: Boolean) {
        if (_windowActive.value == active) return
        _windowActive.value = active
        dispatch(CoreCommand.SetWindowActive(active))
    }

    fun recommendedPollIntervalMs(): Long {
        val active = _windowActive.value
        val hasActiveAgentStream = active && _snapshot.value.panels.values.any { panel ->
            panel.bricks.any { brick ->
                (brick is BrickDto.Composer && brick.composer.busy) ||
                    (brick is BrickDto.ListView && panel.kind == "agent.sessions" && brick.model.rows.any { row -> row.badgeLabel == "running" })
            }
        }
        if (hasActiveAgentStream) {
            return 40L
        }
        val idleCap = if (active) 500L else 1000L
        val timerCap = if (active) 350L else 1000L
        val deadline = nextTimerAtElapsedMs ?: return idleCap
        val remaining = (deadline - SystemClock.elapsedRealtime()).coerceAtLeast(50L)
        return minOf(remaining, timerCap)
    }

    fun pollMailIfNeeded() {
        val nowMs = SystemClock.elapsedRealtime()
        val seq = runCatching { CoreBridge.nativeMailWakeSeq() }.getOrDefault(lastMailWakeSeq)
        val timerDue = nextTimerAtElapsedMs?.let { nowMs >= it } == true
        if (seq != lastMailWakeSeq || timerDue) {
            if (timerDue) {
                nextTimerAtElapsedMs = null
            }
            // Passes current `windowActive` so auto-read dwell stays strictly paused when
            // inactive/unfocused while incoming mail wakes and draft autosaves still drain!
            dispatch(CoreCommand.Tick(nowMs = null, windowActive = _windowActive.value))
        }
    }

    private fun decodeSnapshot(raw: String?, currentRevision: Long): AppSnapshot? {
        if (raw.isNullOrBlank()) {
            Log.e(TAG, "Native bridge returned null/empty snapshot JSON")
            return null
        }
        val decoded = runCatching {
            SnapshotCodec.decodeSnapshot(raw)
        }.onFailure { err ->
            Log.e(TAG, "Failed to decode AppSnapshot JSON", err)
        }.getOrNull() ?: return null

        if (decoded.lastError != null) {
            Log.w(TAG, "Core command reported error: ${decoded.lastError}")
        }
        if (decoded.revision < currentRevision) {
            Log.w(TAG, "Ignoring stale snapshot revision ${decoded.revision} < $currentRevision")
            return null
        }
        return decoded
    }

    private fun flushEffectsSafely(effects: List<EffectDto>) {
        if (effects.isEmpty()) return
        runCatching {
            for (eff in effects) {
                when (eff.kind) {
                    "copyToClipboard" -> if (eff.text != null) {
                        val cm = appContext.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                        cm?.setPrimaryClip(ClipData.newPlainText(eff.label, eff.text))
                    }
                    "openUrl" -> if (eff.text != null) {
                        if (isGmailOAuthLaunchEffect(eff.kind, eff.label)) {
                            onLaunchOAuthUrl(eff.text)
                        } else {
                            MailPlatformBridge.openExternalUrl(appContext, eff.text)
                        }
                    }
                    "oauthFinished" -> {
                        OAuthKeepAliveService.stop(appContext)
                    }
                    "openFile" -> if (eff.text != null) {
                        MailPlatformBridge.openLocalFile(appContext, eff.text, eff.label)
                    }
                    "pickAttachment" -> if (eff.text != null) {
                        val pid = eff.label.toLongOrNull() ?: 0L
                        onPickAttachmentRequest(pid, eff.text)
                    }
                    "toggleMedia" -> {
                        val pid = eff.label.toLongOrNull() ?: 0L
                        if (pid != 0L) {
                            mediaCoordinator.toggleForPanel(pid, _snapshot.value)
                        }
                    }
                    "filesOpenOs" -> if (eff.text != null) {
                        FilesPlatformBridge.openLocalFile(
                            context = appContext,
                            localPath = eff.text,
                            mimeType = eff.label,
                            isAttachment = eff.extra == "attachment",
                        )
                    }
                    "filesRequestStoragePermission" -> {
                        onRequestStoragePermission()
                    }
                    "filesClosePdfDoc" -> {
                        eff.label.toLongOrNull()?.let { docId ->
                            FilesPlatformBridge.evictPdfDoc(docId)
                        }
                    }
                    "filesMediaControl" -> if (eff.extra != null) {
                        val ctrl = runCatching {
                            SnapshotCodec.lenientJson.decodeFromString<FilesMediaControlPayload>(eff.extra)
                        }.getOrNull()
                        if (ctrl != null) {
                            filesMediaCoordinator.applyControl(
                                panelId = ctrl.panelId,
                                mediaId = ctrl.mediaId,
                                localPath = ctrl.localPath,
                                playing = ctrl.playing,
                                seekMs = ctrl.seekMs,
                                release = ctrl.release,
                            )
                        }
                    }
                }
            }
        }.onFailure { err ->
            Log.e(TAG, "Failed to flush OS effects", err)
        }
    }

    private fun dispatch(command: CoreCommand) {
        val payload = SnapshotCodec.encodeCommand(command)
        val raw = runCatching { CoreBridge.nativeDispatch(payload) }
            .onFailure { Log.e(TAG, "nativeDispatch failed for ${command::class.simpleName}", it) }
            .getOrNull()
        val next = decodeSnapshot(raw, currentRevision = _snapshot.value.revision) ?: return
        commitSnapshot(next)
    }

    fun tapListRow(
        panelId: Long,
        rowKey: String,
        openFocused: Boolean,
        listId: String? = null,
        generation: Long? = null,
    ) = dispatch(CoreCommand.TapListRow(panelId, rowKey, openFocused, listId, generation))

    fun toggleListMark(
        panelId: Long,
        rowKey: String,
        listId: String? = null,
        generation: Long? = null,
    ) = dispatch(CoreCommand.ToggleListMark(panelId, rowKey, listId, generation))

    fun setListFilter(
        panelId: Long,
        text: String,
        listId: String? = null,
        generation: Long? = null,
    ) = dispatch(CoreCommand.SetListFilter(panelId, text, listId, generation))

    fun focusListFilter(
        panelId: Long,
        focused: Boolean,
        listId: String? = null,
        generation: Long? = null,
    ) = dispatch(CoreCommand.FocusListFilter(panelId, focused, listId, generation))

    fun clearListFilter(panelId: Long, listId: String? = null, generation: Long? = null) =
        dispatch(CoreCommand.ClearListFilter(panelId, listId, generation))

    fun insertListTag(
        panelId: Long,
        tag: String,
        listId: String? = null,
        generation: Long? = null,
    ) = dispatch(CoreCommand.InsertListTag(panelId, tag, listId, generation))

    fun applyAutocomplete(
        panelId: Long,
        index: Int,
        listId: String? = null,
        generation: Long? = null,
    ) = dispatch(CoreCommand.ApplyAutocomplete(panelId, index, listId, generation))

    fun clearListMarks(panelId: Long, listId: String? = null, generation: Long? = null) =
        dispatch(CoreCommand.ClearListMarks(panelId, listId, generation))

    fun runPanelAction(panelId: Long, actionId: String) =
        dispatch(CoreCommand.RunPanelAction(panelId, actionId))

    fun openNavTarget(panelId: Long, target: NavTargetDto, asPreview: Boolean) =
        dispatch(CoreCommand.OpenNavTarget(panelId, target.kind, target.arg, target.label, asPreview))

    fun focusPanel(panelId: Long) =
        dispatch(CoreCommand.FocusPanel(panelId))

    fun focusMainIndex(index: Int) =
        dispatch(CoreCommand.FocusMainIndex(index))

    fun focusSidebarRegion() =
        dispatch(CoreCommand.FocusSidebarRegion)

    fun setSidebarOpen(open: Boolean, focus: Boolean = false) =
        dispatch(CoreCommand.SetSidebarOpen(open, focus))

    fun selectSidebarHierarchy(index: Int) =
        dispatch(CoreCommand.SelectSidebarHierarchy(index))

    fun sidebarBack() = dispatch(CoreCommand.SidebarBack)
    fun sidebarForward() = dispatch(CoreCommand.SidebarForward)
    fun focusSidebarDepth(index: Int) = dispatch(CoreCommand.FocusSidebarDepth(index))
    fun moveFocusedToSidebar() = dispatch(CoreCommand.MoveFocusedToSidebar)
    fun moveSidebarToMain() = dispatch(CoreCommand.MoveSidebarToMain)
    fun extractFocusedToNewLocus() = dispatch(CoreCommand.ExtractFocusedToNewLocus)

    fun closePanel(panelId: Long) =
        dispatch(CoreCommand.ClosePanel(panelId))

    fun relocatePanel(panelId: Long, destination: String, targetLocusId: Long? = null) =
        dispatch(CoreCommand.RelocatePanel(panelId, destination, targetLocusId))

    fun toggleOverview() = dispatch(CoreCommand.ToggleOverview)
    fun setOverviewOpen(open: Boolean) = dispatch(CoreCommand.SetOverviewOpen(open))
    fun toggleFullscreen() = dispatch(CoreCommand.ToggleFullscreen)
    fun togglePanelFullscreen(panelId: Long) = dispatch(CoreCommand.TogglePanelFullscreen(panelId))
    fun exitFullscreen() = dispatch(CoreCommand.ExitFullscreen)
    fun switchLocusIndex(index: Int) = dispatch(CoreCommand.SwitchLocusIndex(index))
    fun switchLocusById(locusId: Long) = dispatch(CoreCommand.SwitchLocusById(locusId))
    fun switchToRecentLocus() = dispatch(CoreCommand.SwitchToRecentLocus)
    fun stepActiveLocus(forward: Boolean) = dispatch(CoreCommand.StepActiveLocus(forward))
    fun setOverlay(mode: String) = dispatch(CoreCommand.SetOverlay(mode))
    fun setLauncherQuery(query: String) = dispatch(CoreCommand.SetLauncherQuery(query))

    fun launchTemplate(kind: String, arg: String, destination: String, focusSidebar: Boolean = true) =
        dispatch(CoreCommand.LaunchTemplate(kind, arg, destination, focusSidebar))

    fun switchExistingPanel(panelId: Long) = dispatch(CoreCommand.SwitchExistingPanel(panelId))
    fun moveExistingToSidebar(panelId: Long) = dispatch(CoreCommand.MoveExistingToSidebar(panelId))
    fun extractExistingToNewLocus(panelId: Long) = dispatch(CoreCommand.ExtractExistingToNewLocus(panelId))

    fun editPanelText(
        panelId: Long,
        text: String,
        selectionStart: Int? = null,
        selectionEnd: Int? = null,
        beforeSelectionStart: Int? = null,
        beforeSelectionEnd: Int? = null,
    ) {
        dispatch(
            CoreCommand.EditPanelText(
                panelId = panelId,
                text = text,
                selectionStart = selectionStart,
                selectionEnd = selectionEnd,
                beforeSelectionStart = beforeSelectionStart,
                beforeSelectionEnd = beforeSelectionEnd,
            ),
        )
    }
    fun localUndoPanel(panelId: Long) = dispatch(CoreCommand.LocalUndoPanel(panelId))
    fun localRedoPanel(panelId: Long) = dispatch(CoreCommand.LocalRedoPanel(panelId))

    fun setFormField(panelId: Long, fieldId: String, value: String) {
        dispatch(CoreCommand.SetFormField(panelId, fieldId, value))
    }

    fun selectFormOption(panelId: Long, fieldId: String, value: String) {
        dispatch(CoreCommand.SelectFormOption(panelId, fieldId, value))
    }

    fun removeDraftAttachment(panelId: Long, attachmentId: String) {
        dispatch(CoreCommand.RemoveDraftAttachment(panelId, attachmentId))
    }

    fun addDraftAttachment(panelId: Long, draftId: String, picked: PickedAttachmentFile) {
        dispatch(
            CoreCommand.AddDraftAttachment(
                panelId = panelId,
                draftId = draftId,
                filename = picked.filename,
                mimeType = picked.mimeType,
                sizeBytes = picked.sizeBytes,
                localPath = picked.localPath,
            ),
        )
    }

    fun toggleFeedEntry(panelId: Long, messageId: String) =
        dispatch(CoreCommand.ToggleFeedEntry(panelId, messageId))

    fun toggleRichQuote(panelId: Long, quoteKey: String) =
        dispatch(CoreCommand.ToggleRichQuote(panelId, quoteKey))

    fun openExternalUrl(url: String, panelId: Long? = null) =
        dispatch(CoreCommand.OpenExternalUrl(url, panelId))

    fun clickAttachment(panelId: Long, messageId: String, attachmentId: String) =
        dispatch(CoreCommand.ClickAttachment(panelId, messageId, attachmentId))

    fun openMailtoUri(uri: String) =
        dispatch(CoreCommand.OpenMailtoUri(uri))

    fun completeGmailOAuth(code: String, state: String) =
        dispatch(CoreCommand.CompleteGmailOAuth(code, state))

    fun copyFocusedContext() = dispatch(CoreCommand.CopyFocusedContext)
    fun copyPanelContext(panelId: Long) = dispatch(CoreCommand.CopyPanelContext(panelId))
    fun copyInspectedContext() = dispatch(CoreCommand.CopyInspectedContext)
    fun jumpToInspectedPanel() = dispatch(CoreCommand.JumpToInspectedPanel)
    fun startAgentChatWithFocusedPanel() = dispatch(CoreCommand.StartAgentChatWithFocusedPanel)
    fun startAgentChatWithPanel(panelId: Long) = dispatch(CoreCommand.StartAgentChatWithPanel(panelId))
    fun pastePanelContext(panelId: Long, text: String, appendIfNotContext: Boolean = true) =
        dispatch(CoreCommand.PastePanelContext(panelId, text, appendIfNotContext))
    fun removeComposerPill(panelId: Long, index: Int) = dispatch(CoreCommand.RemoveComposerPill(panelId, index))
    fun toggleComposerPicker(panelId: Long, open: Boolean? = null) =
        dispatch(CoreCommand.ToggleComposerPicker(panelId, open))
    fun setComposerPickerQuery(panelId: Long, query: String) =
        dispatch(CoreCommand.SetComposerPickerQuery(panelId, query))
    fun confirmComposerPicker(panelId: Long, index: Int? = null) =
        dispatch(CoreCommand.ConfirmComposerPicker(panelId, index))
    fun selectAgentModel(panelId: Long, modelId: String) =
        dispatch(CoreCommand.SelectAgentModel(panelId, modelId))
    fun sendAgentComposer(panelId: Long) = dispatch(CoreCommand.SendAgentComposer(panelId))
    fun toggleAgentThinking(panelId: Long, turnId: String) =
        dispatch(CoreCommand.ToggleAgentThinking(panelId, turnId))
    fun toggleAgentCall(panelId: Long, callId: String) =
        dispatch(CoreCommand.ToggleAgentCall(panelId, callId))
    fun resolveAgentApproval(chatId: String, runId: String, callId: String, allow: Boolean) =
        dispatch(CoreCommand.ResolveAgentApproval(chatId, runId, callId, allow))
    fun inspectLivePill(kind: String, arg: String) =
        dispatch(CoreCommand.InspectLivePill(kind, arg))
    fun inspectFrozenPill(pill: FrozenContextPillDto) =
        dispatch(
            CoreCommand.InspectFrozenPill(
                kind = pill.kind,
                arg = pill.arg,
                title = pill.title,
                about = pill.about,
                renderedMarkdown = pill.renderedMarkdown,
            ),
        )
    fun readClipboardText(): String? = runCatching {
        val cm = appContext.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        cm?.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(appContext)?.toString()
    }.getOrNull()
    fun navBack() = dispatch(CoreCommand.NavBack)
    fun navForward() = dispatch(CoreCommand.NavForward)
    fun navJumpTo(index: Int) = dispatch(CoreCommand.NavJumpTo(index))
    fun triggerGlobalAlert(alertId: Long) = dispatch(CoreCommand.TriggerGlobalAlert(alertId))
    fun dismissGlobalAlert(alertId: Long) = dispatch(CoreCommand.DismissGlobalAlert(alertId))
    fun openEffects(inSidebar: Boolean) = dispatch(CoreCommand.OpenEffects(inSidebar))
    fun simulateSyncError() = dispatch(CoreCommand.SimulateSyncError)

    fun customPanelEvent(
        panelId: Long,
        generation: Long,
        callbackId: Long,
        payloadJson: String = "{}",
    ) = dispatch(CoreCommand.CustomPanelEvent(panelId, generation, callbackId, payloadJson))

    fun setCustomPanelInput(
        panelId: Long,
        generation: Long,
        inputId: String,
        value: String,
        onChange: Long? = null,
    ) = dispatch(CoreCommand.SetCustomPanelInput(panelId, generation, inputId, value, onChange))

    fun submitCustomPanelInput(panelId: Long, generation: Long, inputId: String) =
        dispatch(CoreCommand.SubmitCustomPanelInput(panelId, generation, inputId))

    fun setViewportPosture(posture: String) =
        dispatch(CoreCommand.SetViewportPosture(posture))

    fun toggleFormField(panelId: Long, fieldId: String) =
        dispatch(CoreCommand.ToggleFormField(panelId, fieldId))

    fun calendarSelectEvent(panelId: Long, eventId: String, promote: Boolean = false) =
        dispatch(CoreCommand.CalendarSelectEvent(panelId, eventId, promote))

    fun calendarSelectDate(panelId: Long, date: String, openAgenda: Boolean = false) =
        dispatch(CoreCommand.CalendarSelectDate(panelId, date, openAgenda))

    fun calendarGridDragCreate(panelId: Long, date: String, startMin: Int, endMin: Int) =
        dispatch(CoreCommand.CalendarGridDragCreate(panelId, date, startMin, endMin))

    fun calendarGridDragReschedule(
        panelId: Long,
        eventId: String,
        newDate: String,
        newStartMin: Int,
        newEndMin: Int,
    ) = dispatch(
        CoreCommand.CalendarGridDragReschedule(panelId, eventId, newDate, newStartMin, newEndMin),
    )

    fun calendarSetFilter(panelId: Long, text: String) =
        dispatch(CoreCommand.CalendarSetFilter(panelId, text))

    fun calendarTracksSelectSlot(panelId: Long, startMin: Int) =
        dispatch(CoreCommand.CalendarTracksSelectSlot(panelId, startMin))

    fun copyTextToClipboard(label: String, text: String) {
        val cm = appContext.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        cm?.setPrimaryClip(ClipData.newPlainText(label, text))
    }

    fun copyCodeBlock(blockId: String, text: String) {
        dispatch(CoreCommand.CopyText(text))
        val gen = copiedCodeTracker.markCopied(blockId, text)
        _copiedCodeBlock.value = copiedCodeTracker.current
        clearCopiedCodeRunnable?.let { mainHandler.removeCallbacks(it) }
        val r = Runnable {
            if (copiedCodeTracker.clearIfGenMatches(gen)) {
                _copiedCodeBlock.value = null
            }
        }
        clearCopiedCodeRunnable = r
        mainHandler.postDelayed(r, 1500L)
    }

    fun filesNavigateCrumb(panelId: Long, path: String) =
        dispatch(CoreCommand.FilesNavigateCrumb(panelId, path))

    fun filesSetPathBarInput(panelId: Long, input: String) =
        dispatch(CoreCommand.FilesSetPathBarInput(panelId, input))

    fun filesStepPathCompletion(panelId: Long, delta: Int) =
        dispatch(CoreCommand.FilesStepPathCompletion(panelId, delta))

    fun filesAcceptPathCompletion(panelId: Long, index: Int? = null) =
        dispatch(CoreCommand.FilesAcceptPathCompletion(panelId, index))

    fun filesSubmitPathBar(panelId: Long) =
        dispatch(CoreCommand.FilesSubmitPathBar(panelId))

    fun filesCancelPathBar(panelId: Long) =
        dispatch(CoreCommand.FilesCancelPathBar(panelId))

    fun filesSetPdfPage(panelId: Long, page: Int) =
        dispatch(CoreCommand.FilesSetPdfPage(panelId, page))

    fun filesSyncPdfVisiblePage(panelId: Long, page: Int) =
        dispatch(CoreCommand.FilesSyncPdfVisiblePage(panelId, page))

    fun filesPauseMediaOffscreen(panelId: Long) =
        dispatch(CoreCommand.FilesPauseMediaOffscreen(panelId))

    fun filesSeekMedia(panelId: Long, positionMs: Long) =
        dispatch(CoreCommand.FilesSeekMedia(panelId, positionMs))

    fun filesMediaProgress(
        panelId: Long,
        playing: Boolean,
        positionMs: Long,
        durationMs: Long? = null,
        aspectW: Int? = null,
        aspectH: Int? = null,
        error: String? = null,
    ) = dispatch(
        CoreCommand.FilesMediaProgress(
            panelId = panelId,
            playing = playing,
            positionMs = positionMs,
            durationMs = durationMs,
            aspectW = aspectW,
            aspectH = aspectH,
            error = error,
        ),
    )

    fun filesStoragePermissionChanged(granted: Boolean) =
        dispatch(CoreCommand.FilesStoragePermissionChanged(granted))

    fun filesDropPaths(panelId: Long, paths: List<String>) =
        dispatch(CoreCommand.FilesDropPaths(panelId, paths))

    internal fun saveWorkspaceState(cmd: CoreCommand.SaveWorkspaceState, flush: Boolean = false) {
        // Persist directly via nativeSaveWorkspaceState without running serialize_and_clear_pending
        // (preserving queued host_effects/last_error) and writing off the UI thread.
        val payload = SnapshotCodec.encodeCommand(cmd)
        runCatching { CoreBridge.nativeSaveWorkspaceState(payload, flush) }
            .onFailure { Log.e(TAG, "saveWorkspaceState failed", it) }
    }

    fun consumeRestoredScroll(panelId: Long, body: Boolean = false, listId: String? = null) =
        dispatch(CoreCommand.ConsumeRestoredScroll(panelId = panelId, body = body, listId = listId))

    private companion object {
        const val TAG = "SuperappCoreStore"
    }
}
