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
import android.util.Log
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.State
import androidx.compose.runtime.mutableStateOf
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

object CoreBridge {
    init {
        System.loadLibrary("superapp_android")
    }

    external fun nativeInit(): String?
    external fun nativeDispatch(commandJson: String): String?
}

// =============================================================================
// Snapshot DTOs (1:1 with `crates/android-jni/src/dto.rs`)
// =============================================================================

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
    val lastError: String? = null,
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
    ) : BrickDto
}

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
data class FeedEntryDto(
    val id: String,
    val author: String,
    val role: String? = null,
    val timestamp: String,
    val body: String,
    val emphasized: Boolean,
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
    val hasTarget: Boolean,
    val isCursor: Boolean,
    val isMarked: Boolean,
    val isRetained: Boolean,
)

@Immutable
@Serializable
data class ListViewModelDto(
    val id: String,
    val placeholder: String,
    val columns: List<String> = emptyList(),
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
)

// =============================================================================
// Strongly Typed Command Contract (1:1 with `crates/android-jni/src/command.rs`)
// =============================================================================

@Serializable
private sealed interface CoreCommand {
    @Serializable
    @SerialName("tapListRow")
    data class TapListRow(val panelId: Long, val rowKey: String, val openFocused: Boolean) : CoreCommand

    @Serializable
    @SerialName("toggleListMark")
    data class ToggleListMark(val panelId: Long, val rowKey: String) : CoreCommand

    @Serializable
    @SerialName("setListFilter")
    data class SetListFilter(val panelId: Long, val text: String) : CoreCommand

    @Serializable
    @SerialName("focusListFilter")
    data class FocusListFilter(val panelId: Long, val focused: Boolean) : CoreCommand

    @Serializable
    @SerialName("clearListFilter")
    data class ClearListFilter(val panelId: Long) : CoreCommand

    @Serializable
    @SerialName("insertListTag")
    data class InsertListTag(val panelId: Long, val tag: String) : CoreCommand

    @Serializable
    @SerialName("applyAutocomplete")
    data class ApplyAutocomplete(val panelId: Long, val index: Int) : CoreCommand

    @Serializable
    @SerialName("clearListMarks")
    data class ClearListMarks(val panelId: Long) : CoreCommand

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
    data class EditPanelText(val panelId: Long, val text: String) : CoreCommand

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
}

// =============================================================================
// Reactive Store wrapping Rust CoreBridge + Android Clipboard Effects
// =============================================================================

class CoreStore(private val appContext: Context) {
    private val json = Json {
        ignoreUnknownKeys = true
        encodeDefaults = true
        classDiscriminator = "type"
    }

    private val _snapshot = mutableStateOf(AppSnapshot())
    val snapshot: State<AppSnapshot> = _snapshot

    init {
        val raw = runCatching { CoreBridge.nativeInit() }
            .onFailure { Log.e(TAG, "nativeInit failed", it) }
            .getOrNull()
        val initial = decodeSnapshot(raw, currentRevision = 0L)
        if (initial != null) {
            _snapshot.value = initial
            flushEffectsSafely(initial.pendingEffects)
        }
    }

    private fun decodeSnapshot(raw: String?, currentRevision: Long): AppSnapshot? {
        if (raw.isNullOrBlank()) {
            Log.e(TAG, "Native bridge returned null/empty snapshot JSON")
            return null
        }
        val decoded = runCatching {
            json.decodeFromString(AppSnapshot.serializer(), raw)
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
                if (eff.kind == "copyToClipboard" && eff.text != null) {
                    val cm = appContext.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                    cm?.setPrimaryClip(ClipData.newPlainText(eff.label, eff.text))
                }
            }
        }.onFailure { err ->
            Log.e(TAG, "Failed to flush OS effects", err)
        }
    }

    private fun dispatch(command: CoreCommand) {
        val payload = json.encodeToString(CoreCommand.serializer(), command)
        val raw = runCatching { CoreBridge.nativeDispatch(payload) }
            .onFailure { Log.e(TAG, "nativeDispatch failed for $payload", it) }
            .getOrNull()
        val next = decodeSnapshot(raw, currentRevision = _snapshot.value.revision) ?: return
        _snapshot.value = next
        flushEffectsSafely(next.pendingEffects)
    }

    fun tapListRow(panelId: Long, rowKey: String, openFocused: Boolean) =
        dispatch(CoreCommand.TapListRow(panelId, rowKey, openFocused))

    fun toggleListMark(panelId: Long, rowKey: String) =
        dispatch(CoreCommand.ToggleListMark(panelId, rowKey))

    fun setListFilter(panelId: Long, text: String) =
        dispatch(CoreCommand.SetListFilter(panelId, text))

    fun focusListFilter(panelId: Long, focused: Boolean) =
        dispatch(CoreCommand.FocusListFilter(panelId, focused))

    fun clearListFilter(panelId: Long) =
        dispatch(CoreCommand.ClearListFilter(panelId))

    fun insertListTag(panelId: Long, tag: String) =
        dispatch(CoreCommand.InsertListTag(panelId, tag))

    fun applyAutocomplete(panelId: Long, index: Int) =
        dispatch(CoreCommand.ApplyAutocomplete(panelId, index))

    fun clearListMarks(panelId: Long) =
        dispatch(CoreCommand.ClearListMarks(panelId))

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

    fun editPanelText(panelId: Long, text: String) = dispatch(CoreCommand.EditPanelText(panelId, text))
    fun localUndoPanel(panelId: Long) = dispatch(CoreCommand.LocalUndoPanel(panelId))
    fun localRedoPanel(panelId: Long) = dispatch(CoreCommand.LocalRedoPanel(panelId))

    fun copyFocusedContext() = dispatch(CoreCommand.CopyFocusedContext)
    fun navBack() = dispatch(CoreCommand.NavBack)
    fun navForward() = dispatch(CoreCommand.NavForward)
    fun navJumpTo(index: Int) = dispatch(CoreCommand.NavJumpTo(index))
    fun triggerGlobalAlert(alertId: Long) = dispatch(CoreCommand.TriggerGlobalAlert(alertId))
    fun dismissGlobalAlert(alertId: Long) = dispatch(CoreCommand.DismissGlobalAlert(alertId))
    fun openEffects(inSidebar: Boolean) = dispatch(CoreCommand.OpenEffects(inSidebar))
    fun simulateSyncError() = dispatch(CoreCommand.SimulateSyncError)

    private companion object {
        const val TAG = "SuperappCoreStore"
    }
}
