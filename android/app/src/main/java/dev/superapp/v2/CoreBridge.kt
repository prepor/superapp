/**
 * JNI bridge (`libsuperapp_android.so`), `@Serializable` snapshot DTOs, and
 * reactive `CoreStore` state holder wrapping the shared Rust `superapp-core` engine.
 *
 * Dispatches JSON commands synchronously to `ShellState`, updates `State<AppSnapshot>`,
 * and executes drained OS effects (e.g., `CopyToClipboard`) on Android.
 */
package dev.superapp.v2

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import androidx.compose.runtime.State
import androidx.compose.runtime.mutableStateOf
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

object CoreBridge {
    init {
        System.loadLibrary("superapp_android")
    }

    external fun nativeInit(): String
    external fun nativeDispatch(commandJson: String): String
}

// =============================================================================
// Snapshot DTOs (1:1 with `crates/android-jni/src/lib.rs`)
// =============================================================================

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
    val historyCursor: Int = 0,
    val canNavBack: Boolean = false,
    val canNavForward: Boolean = false,
    val effectsTotal: Int = 0,
    val effectsFailed: Int = 0,
    val pendingEffects: List<EffectDto> = emptyList(),
) {
    fun currentLocus(): LocusDto? = loci.getOrNull(activeLocus)
    fun panel(id: Long?): PanelViewDto? = id?.let { panels[it.toString()] }
}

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
    val actions: List<PanelActionDto>,
)

@Serializable
sealed interface BrickDto {
    @Serializable
    @SerialName("header")
    data class Header(
        val eyebrow: String? = null,
        val title: String,
        val stats: List<InlineStatDto> = emptyList(),
    ) : BrickDto

    @Serializable
    @SerialName("listView")
    data class ListView(
        val model: ListViewModelDto,
    ) : BrickDto

    @Serializable
    @SerialName("meta")
    data class Meta(
        val entries: List<MetaEntryDto>,
    ) : BrickDto

    @Serializable
    @SerialName("text")
    data class Text(
        val blocks: List<TextBlockDto>,
    ) : BrickDto

    @Serializable
    @SerialName("feed")
    data class Feed(
        val entries: List<FeedEntryDto>,
    ) : BrickDto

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

@Serializable
data class InlineStatDto(
    val label: String,
    val value: String,
    val tone: String,
)

@Serializable
data class NavTargetDto(
    val kind: String,
    val arg: String,
    val label: String,
)

@Serializable
data class MetaEntryDto(
    val key: String,
    val value: String,
    val link: NavTargetDto? = null,
)

@Serializable
data class TextBlockDto(
    val kind: String,
    val language: String? = null,
    val caption: String? = null,
    val tone: String? = null,
    val content: String,
)

@Serializable
data class FeedEntryDto(
    val id: String,
    val author: String,
    val role: String? = null,
    val timestamp: String,
    val body: String,
    val emphasized: Boolean,
)

@Serializable
data class AutocompleteDto(
    val display: String,
    val detail: String,
    val insertText: String,
)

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

@Serializable
data class PanelActionDto(
    val id: String,
    val label: String,
    val tone: String,
    val enabled: Boolean,
    val description: String = "",
)

@Serializable
data class GlobalAlertDto(
    val id: Long,
    val message: String,
    val tone: String,
    val actionLabel: String,
)

@Serializable
data class FooterSnapshotDto(
    val focusedActions: List<PanelActionDto> = emptyList(),
    val hasPreview: Boolean = false,
    val previewActions: List<PanelActionDto> = emptyList(),
    val globalAlerts: List<GlobalAlertDto> = emptyList(),
)

@Serializable
data class ExistingMatchDto(
    val panelId: Long,
    val locusId: Long,
    val locusIndex: Int,
    val inSidebar: Boolean,
    val descendantCount: Int,
)

@Serializable
data class LauncherItemDto(
    val kind: String,
    val arg: String,
    val title: String,
    val kindLabel: String,
    val subtitle: String,
    val existing: ExistingMatchDto? = null,
)

@Serializable
data class SqlQueryDto(
    val name: String,
    val sql: String,
    val rowsReturned: Int,
)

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

@Serializable
data class NavEntryDto(
    val seq: Long,
    val kindLabel: String,
    val locusIndex: Int,
    val panelId: Long,
    val title: String,
)

@Serializable
data class EffectDto(
    val kind: String,
    val label: String,
    val text: String? = null,
)

// =============================================================================
// Reactive Store wrapping Rust CoreBridge + Android Clipboard Effects
// =============================================================================

class CoreStore(private val appContext: Context) {
    private val json = Json {
        ignoreUnknownKeys = true
        classDiscriminator = "type"
    }

    private val _snapshot = mutableStateOf(decodeSnapshot(CoreBridge.nativeInit()))
    val snapshot: State<AppSnapshot> = _snapshot

    private fun decodeSnapshot(raw: String): AppSnapshot {
        val snap = json.decodeFromString(AppSnapshot.serializer(), raw)
        flushEffects(snap.pendingEffects)
        return snap
    }

    private fun flushEffects(effects: List<EffectDto>) {
        for (eff in effects) {
            if (eff.kind == "copyToClipboard" && eff.text != null) {
                val cm = appContext.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                cm?.setPrimaryClip(ClipData.newPlainText(eff.label, eff.text))
            }
        }
    }

    private fun dispatch(obj: JsonObject) {
        val raw = CoreBridge.nativeDispatch(obj.toString())
        _snapshot.value = decodeSnapshot(raw)
    }

    fun tapListRow(panelId: Long, rowKey: String, openFocused: Boolean) = dispatch(
        buildJsonObject {
            put("type", "tapListRow")
            put("panelId", panelId)
            put("rowKey", rowKey)
            put("openFocused", openFocused)
        }
    )

    fun toggleListMark(panelId: Long, rowKey: String) = dispatch(
        buildJsonObject {
            put("type", "toggleListMark")
            put("panelId", panelId)
            put("rowKey", rowKey)
        }
    )

    fun setListFilter(panelId: Long, text: String) = dispatch(
        buildJsonObject {
            put("type", "setListFilter")
            put("panelId", panelId)
            put("text", text)
        }
    )

    fun focusListFilter(panelId: Long, focused: Boolean) = dispatch(
        buildJsonObject {
            put("type", "focusListFilter")
            put("panelId", panelId)
            put("focused", focused)
        }
    )

    fun clearListFilter(panelId: Long) = dispatch(
        buildJsonObject {
            put("type", "clearListFilter")
            put("panelId", panelId)
        }
    )

    fun insertListTag(panelId: Long, tag: String) = dispatch(
        buildJsonObject {
            put("type", "insertListTag")
            put("panelId", panelId)
            put("tag", tag)
        }
    )

    fun applyAutocomplete(panelId: Long, index: Int) = dispatch(
        buildJsonObject {
            put("type", "applyAutocomplete")
            put("panelId", panelId)
            put("index", index)
        }
    )

    fun clearListMarks(panelId: Long) = dispatch(
        buildJsonObject {
            put("type", "clearListMarks")
            put("panelId", panelId)
        }
    )

    fun runPanelAction(panelId: Long, actionId: String) = dispatch(
        buildJsonObject {
            put("type", "runPanelAction")
            put("panelId", panelId)
            put("actionId", actionId)
        }
    )

    fun openNavTarget(panelId: Long, target: NavTargetDto, asPreview: Boolean) = dispatch(
        buildJsonObject {
            put("type", "openNavTarget")
            put("panelId", panelId)
            put("kind", target.kind)
            put("arg", target.arg)
            put("label", target.label)
            put("asPreview", asPreview)
        }
    )

    fun focusPanel(panelId: Long) = dispatch(
        buildJsonObject {
            put("type", "focusPanel")
            put("panelId", panelId)
        }
    )

    fun focusMainIndex(index: Int) = dispatch(
        buildJsonObject {
            put("type", "focusMainIndex")
            put("index", index)
        }
    )

    fun focusMainRegion() = dispatch(buildJsonObject { put("type", "focusMainRegion") })
    fun focusSidebarRegion() = dispatch(buildJsonObject { put("type", "focusSidebarRegion") })
    fun toggleSidebar() = dispatch(buildJsonObject { put("type", "toggleSidebar") })

    fun setSidebarOpen(open: Boolean) = dispatch(
        buildJsonObject {
            put("type", "setSidebarOpen")
            put("open", open)
        }
    )

    fun selectSidebarHierarchy(index: Int) = dispatch(
        buildJsonObject {
            put("type", "selectSidebarHierarchy")
            put("index", index)
        }
    )

    fun sidebarBack() = dispatch(buildJsonObject { put("type", "sidebarBack") })
    fun sidebarForward() = dispatch(buildJsonObject { put("type", "sidebarForward") })
    fun focusSidebarDepth(index: Int) = dispatch(buildJsonObject {
        put("type", "focusSidebarDepth")
        put("index", index)
    })
    fun moveFocusedToSidebar() = dispatch(buildJsonObject { put("type", "moveFocusedToSidebar") })
    fun moveSidebarToMain() = dispatch(buildJsonObject { put("type", "moveSidebarToMain") })
    fun extractFocusedToNewLocus() = dispatch(buildJsonObject { put("type", "extractFocusedToNewLocus") })

    fun closePanel(panelId: Long) = dispatch(
        buildJsonObject {
            put("type", "closePanel")
            put("panelId", panelId)
        }
    )

    fun relocatePanel(panelId: Long, destination: String, targetLocusId: Long? = null) = dispatch(
        buildJsonObject {
            put("type", "relocatePanel")
            put("panelId", panelId)
            put("destination", destination)
            if (targetLocusId != null) {
                put("targetLocusId", targetLocusId)
            } else {
                put("targetLocusId", JsonPrimitive(null as String?))
            }
        }
    )

    fun toggleOverview() = dispatch(buildJsonObject { put("type", "toggleOverview") })

    fun setOverviewOpen(open: Boolean) = dispatch(
        buildJsonObject {
            put("type", "setOverviewOpen")
            put("open", open)
        }
    )

    fun switchLocusIndex(index: Int) = dispatch(
        buildJsonObject {
            put("type", "switchLocusIndex")
            put("index", index)
        }
    )

    fun switchLocusById(locusId: Long) = dispatch(
        buildJsonObject {
            put("type", "switchLocusById")
            put("locusId", locusId)
        }
    )

    fun switchToRecentLocus() = dispatch(buildJsonObject { put("type", "switchToRecentLocus") })

    fun stepActiveLocus(forward: Boolean) = dispatch(
        buildJsonObject {
            put("type", "stepActiveLocus")
            put("forward", forward)
        }
    )

    fun setOverlay(mode: String) = dispatch(
        buildJsonObject {
            put("type", "setOverlay")
            put("mode", mode)
        }
    )

    fun setLauncherQuery(query: String) = dispatch(
        buildJsonObject {
            put("type", "setLauncherQuery")
            put("query", query)
        }
    )

    fun launchTemplate(kind: String, arg: String, destination: String) = dispatch(
        buildJsonObject {
            put("type", "launchTemplate")
            put("kind", kind)
            put("arg", arg)
            put("destination", destination)
        }
    )

    fun switchExistingPanel(panelId: Long) = dispatch(
        buildJsonObject {
            put("type", "switchExistingPanel")
            put("panelId", panelId)
        }
    )

    fun moveExistingToSidebar(panelId: Long) = dispatch(
        buildJsonObject {
            put("type", "moveExistingToSidebar")
            put("panelId", panelId)
        }
    )

    fun extractExistingToNewLocus(panelId: Long) = dispatch(
        buildJsonObject {
            put("type", "extractExistingToNewLocus")
            put("panelId", panelId)
        }
    )

    fun editFocusedText(text: String) = dispatch(
        buildJsonObject {
            put("type", "editFocusedText")
            put("text", text)
        }
    )

    fun localUndo() = dispatch(buildJsonObject { put("type", "localUndo") })
    fun localRedo() = dispatch(buildJsonObject { put("type", "localRedo") })
    fun copyFocusedContext() = dispatch(buildJsonObject { put("type", "copyFocusedContext") })
    fun navBack() = dispatch(buildJsonObject { put("type", "navBack") })
    fun navForward() = dispatch(buildJsonObject { put("type", "navForward") })
    fun navJumpTo(index: Int) = dispatch(
        buildJsonObject {
            put("type", "navJumpTo")
            put("index", index)
        }
    )

    fun triggerGlobalAlert(alertId: Long) = dispatch(
        buildJsonObject {
            put("type", "triggerGlobalAlert")
            put("alertId", alertId)
        }
    )

    fun dismissGlobalAlert(alertId: Long) = dispatch(
        buildJsonObject {
            put("type", "dismissGlobalAlert")
            put("alertId", alertId)
        }
    )

    fun openEffects(inSidebar: Boolean) = dispatch(
        buildJsonObject {
            put("type", "openEffects")
            put("inSidebar", inSidebar)
        }
    )

    fun simulateSyncError() = dispatch(buildJsonObject { put("type", "simulateSyncError") })
}
