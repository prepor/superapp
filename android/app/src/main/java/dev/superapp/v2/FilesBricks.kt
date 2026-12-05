/**
 * Native Jetpack Compose renderers for `BrickDto.PathBar` and `BrickDto.FileViewer`:
 * - `PathBarBrick`: clickable breadcrumbs, inline Go To + completion list, New Dir / Rename
 *   prompts, Vermilion confirmation-gated permanent-delete banner, and All files access CTA.
 * - `FileViewerBrick`: selectable Text/Code, pinch-zoomable Image, off-thread binary-JNI PDF
 *   canvas with clickable links & page text copy, GPU-composable `AndroidEmbeddedExternalSurface`
 *   Video + Audio scrubbable playback, and bounded Archive listing.
 *
 * 100% pure monochrome Compose (`BasicText`, zero Material3, zero `SurfaceView` overlays).
 */
package dev.superapp.v2

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import androidx.compose.foundation.AndroidEmbeddedExternalSurface
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import kotlin.math.roundToInt

@Composable
fun PathBarBrick(
    panelId: Long,
    model: PathBarModelDto,
    interactive: Boolean,
    store: CoreStore,
) {
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        when (val mode = model.mode) {
            is PathBarModeDto.Breadcrumbs -> {
                if (model.crumbs.isNotEmpty() || model.sortLabel != null) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(bottom = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Row(
                            modifier = Modifier
                                .weight(1f)
                                .horizontalScroll(rememberScrollState()),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            val lastIdx = model.crumbs.lastIndex
                            model.crumbs.forEachIndexed { idx, crumb ->
                                if (idx > 0) {
                                    Text(
                                        text = "/",
                                        color = SuperappColors.InkMuted,
                                        fontSize = 11.sp,
                                    )
                                }
                                val isLast = idx == lastIdx
                                Box(
                                    modifier = Modifier
                                        .clip(RoundedCornerShape(4.dp))
                                        .then(
                                            if (interactive && !isLast) {
                                                Modifier.clickable {
                                                    store.filesNavigateCrumb(panelId, crumb.path)
                                                }
                                            } else {
                                                Modifier
                                            }
                                        )
                                        .padding(horizontal = 4.dp, vertical = 2.dp),
                                ) {
                                    Text(
                                        text = crumb.label,
                                        color = if (isLast) SuperappColors.Ink else SuperappColors.InkSecondary,
                                        fontSize = 12.sp,
                                        fontWeight = if (isLast) FontWeight.Medium else FontWeight.Normal,
                                        maxLines = 1,
                                    )
                                }
                            }
                        }

                        if (model.sortLabel != null) {
                            Spacer(modifier = Modifier.width(6.dp))
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                if (model.hiddenShown) {
                                    Box(
                                        modifier = Modifier
                                            .clip(RoundedCornerShape(4.dp))
                                            .background(SuperappColors.InsetBg)
                                            .padding(horizontal = 5.dp, vertical = 2.dp),
                                    ) {
                                        Text(
                                            text = ".*",
                                            fontFamily = SuperappColors.Mono,
                                            fontSize = 10.sp,
                                            color = SuperappColors.InkSecondary,
                                        )
                                    }
                                }
                                Text(
                                    text = model.sortLabel,
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 10.sp,
                                    color = SuperappColors.InkMuted,
                                )
                            }
                        }
                    }
                }
            }

            is PathBarModeDto.GoTo -> {
                PathBarInlinePrompt(
                    label = "Go to",
                    value = mode.input,
                    placeholder = "~/path/to/folder",
                    submitLabel = "Go",
                    interactive = interactive,
                    onValueChange = { store.filesSetPathBarInput(panelId, it) },
                    onSubmit = { store.filesSubmitPathBar(panelId) },
                    onCancel = { store.filesCancelPathBar(panelId) },
                )
                if (mode.completions.isNotEmpty()) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(6.dp))
                            .border(1.dp, SuperappColors.Border, RoundedCornerShape(6.dp))
                            .background(SuperappColors.Surface),
                    ) {
                        mode.completions.take(8).forEachIndexed { idx, item ->
                            val isSel = idx == mode.selected
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .background(if (isSel) SuperappColors.CursorBg else SuperappColors.Surface)
                                    .then(
                                        if (interactive) {
                                            Modifier.clickable {
                                                store.filesAcceptPathCompletion(panelId, idx)
                                            }
                                        } else {
                                            Modifier
                                        }
                                    )
                                    .padding(horizontal = 10.dp, vertical = 7.dp),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text(
                                    text = item.label,
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 12.sp,
                                    color = SuperappColors.Ink,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.weight(1f),
                                )
                                if (item.detail.isNotEmpty()) {
                                    Spacer(modifier = Modifier.width(8.dp))
                                    Text(
                                        text = item.detail,
                                        fontSize = 10.sp,
                                        color = SuperappColors.InkMuted,
                                    )
                                }
                            }
                        }
                    }
                }
            }

            is PathBarModeDto.NewDir -> {
                PathBarInlinePrompt(
                    label = "New folder",
                    value = mode.input,
                    placeholder = "folder name",
                    submitLabel = "Create",
                    interactive = interactive,
                    onValueChange = { store.filesSetPathBarInput(panelId, it) },
                    onSubmit = { store.filesSubmitPathBar(panelId) },
                    onCancel = { store.filesCancelPathBar(panelId) },
                )
            }

            is PathBarModeDto.Rename -> {
                PathBarInlinePrompt(
                    label = "Rename",
                    value = mode.input,
                    placeholder = "new name",
                    submitLabel = "Rename",
                    interactive = interactive,
                    onValueChange = { store.filesSetPathBarInput(panelId, it) },
                    onSubmit = { store.filesSubmitPathBar(panelId) },
                    onCancel = { store.filesCancelPathBar(panelId) },
                )
            }

            is PathBarModeDto.ConfirmDelete -> {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(8.dp))
                        .background(SuperappColors.AlertSoft)
                        .border(1.dp, SuperappColors.Alert, RoundedCornerShape(8.dp))
                        .padding(10.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = mode.summary,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = SuperappColors.Alert,
                    )
                    Text(
                        text = "Android has no Trash — this permanently deletes the selected item(s) and cannot be undone.",
                        fontSize = 11.sp,
                        color = SuperappColors.InkSecondary,
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Box(
                            modifier = Modifier
                                .clip(RoundedCornerShape(6.dp))
                                .background(SuperappColors.Alert)
                                .then(
                                    if (interactive) {
                                        Modifier.clickable { store.filesSubmitPathBar(panelId) }
                                    } else {
                                        Modifier
                                    }
                                )
                                .padding(horizontal = 12.dp, vertical = 7.dp),
                        ) {
                            Text(
                                text = "Delete permanently",
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = SuperappColors.InkInverse,
                            )
                        }
                        Box(
                            modifier = Modifier
                                .clip(RoundedCornerShape(6.dp))
                                .border(1.dp, SuperappColors.Border, RoundedCornerShape(6.dp))
                                .background(SuperappColors.Surface)
                                .then(
                                    if (interactive) {
                                        Modifier.clickable { store.filesCancelPathBar(panelId) }
                                    } else {
                                        Modifier
                                    }
                                )
                                .padding(horizontal = 12.dp, vertical = 7.dp),
                        ) {
                            Text(
                                text = "Cancel",
                                fontSize = 12.sp,
                                color = SuperappColors.Ink,
                            )
                        }
                    }
                }
            }
        }

        if (model.permissionRequired) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(SuperappColors.InsetBg)
                    .border(1.dp, SuperappColors.Border, RoundedCornerShape(8.dp))
                    .padding(10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = "Grant All files access to browse device storage",
                    fontSize = 12.sp,
                    color = SuperappColors.Ink,
                    modifier = Modifier.weight(1f),
                )
                Spacer(modifier = Modifier.width(8.dp))
                Box(
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .background(SuperappColors.Ink)
                        .then(
                            if (interactive) {
                                Modifier.clickable {
                                    store.runPanelAction(panelId, "files.grant_storage")
                                }
                            } else {
                                Modifier
                            }
                        )
                        .padding(horizontal = 10.dp, vertical = 6.dp),
                ) {
                    Text(
                        text = "Grant",
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        color = SuperappColors.InkInverse,
                    )
                }
            }
        }

        val statusMsg = model.statusMessage
        if (!statusMsg.isNullOrBlank()) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(6.dp))
                    .background(if (model.statusIsError) SuperappColors.AlertSoft else SuperappColors.InsetBg)
                    .border(
                        1.dp,
                        if (model.statusIsError) SuperappColors.Alert else SuperappColors.BorderSubtle,
                        RoundedCornerShape(6.dp),
                    )
                    .padding(horizontal = 10.dp, vertical = 6.dp),
            ) {
                Text(
                    text = statusMsg,
                    fontSize = 12.sp,
                    color = if (model.statusIsError) SuperappColors.Alert else SuperappColors.InkSecondary,
                )
            }
        }
    }
}

@Composable
private fun PathBarInlinePrompt(
    label: String,
    value: String,
    placeholder: String,
    submitLabel: String,
    interactive: Boolean,
    onValueChange: (String) -> Unit,
    onSubmit: () -> Unit,
    onCancel: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(6.dp))
            .border(1.dp, SuperappColors.BorderFocused, RoundedCornerShape(6.dp))
            .background(SuperappColors.Surface)
            .padding(horizontal = 10.dp, vertical = 7.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(
            text = label,
            fontSize = 11.sp,
            fontWeight = FontWeight.SemiBold,
            color = SuperappColors.InkSecondary,
        )
        Box(modifier = Modifier.weight(1f)) {
            if (value.isEmpty()) {
                Text(
                    text = placeholder,
                    fontFamily = SuperappColors.Mono,
                    fontSize = 12.sp,
                    color = SuperappColors.InkMuted,
                )
            }
            BasicTextField(
                value = value,
                onValueChange = { if (interactive) onValueChange(it) },
                enabled = interactive,
                singleLine = true,
                textStyle = TextStyle(
                    color = SuperappColors.Ink,
                    fontFamily = SuperappColors.Mono,
                    fontSize = 12.sp,
                ),
                cursorBrush = SolidColor(SuperappColors.Ink),
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                keyboardActions = KeyboardActions(onDone = { onSubmit() }),
                modifier = Modifier.fillMaxWidth(),
            )
        }
        Box(
            modifier = Modifier
                .clip(RoundedCornerShape(5.dp))
                .background(SuperappColors.Ink)
                .then(if (interactive) Modifier.clickable { onSubmit() } else Modifier)
                .padding(horizontal = 9.dp, vertical = 4.dp),
        ) {
            Text(
                text = submitLabel,
                fontSize = 11.sp,
                fontWeight = FontWeight.Medium,
                color = SuperappColors.InkInverse,
            )
        }
        Box(
            modifier = Modifier
                .clip(RoundedCornerShape(5.dp))
                .border(1.dp, SuperappColors.Border, RoundedCornerShape(5.dp))
                .then(if (interactive) Modifier.clickable { onCancel() } else Modifier)
                .padding(horizontal = 8.dp, vertical = 4.dp),
        ) {
            Text(
                text = "Cancel",
                fontSize = 11.sp,
                color = SuperappColors.InkSecondary,
            )
        }
    }
}

@Composable
fun FileViewerBrick(
    panelId: Long,
    model: FileViewerModelDto,
    interactive: Boolean,
    store: CoreStore,
    modifier: Modifier = Modifier,
) {
    when (val content = model.content) {
        is FileViewerContentDto.Loading -> {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(SuperappColors.InsetBg)
                    .padding(14.dp),
            ) {
                Text(
                    text = content.label,
                    fontSize = 13.sp,
                    color = SuperappColors.InkMuted,
                )
            }
        }

        is FileViewerContentDto.Error -> {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(SuperappColors.AlertSoft)
                    .border(1.dp, SuperappColors.Alert, RoundedCornerShape(8.dp))
                    .padding(12.dp),
            ) {
                Text(
                    text = content.message,
                    fontSize = 13.sp,
                    color = SuperappColors.Alert,
                )
            }
        }

        is FileViewerContentDto.Empty -> {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(SuperappColors.InsetBg)
                    .padding(14.dp),
            ) {
                Text(
                    text = content.message,
                    fontSize = 13.sp,
                    color = SuperappColors.InkMuted,
                )
            }
        }

        is FileViewerContentDto.Text -> {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(8.dp))
                        .background(if (content.monospace) SuperappColors.InsetBg else SuperappColors.Surface)
                        .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(8.dp))
                        .padding(12.dp),
                ) {
                    if (interactive) {
                        SelectionContainer {
                            Text(
                                text = content.content,
                                fontFamily = if (content.monospace) SuperappColors.Mono else SuperappColors.Sans,
                                fontSize = if (content.monospace) 12.sp else 14.sp,
                                lineHeight = if (content.monospace) 18.sp else 21.sp,
                                color = SuperappColors.Ink,
                            )
                        }
                    } else {
                        Text(
                            text = content.content,
                            fontFamily = if (content.monospace) SuperappColors.Mono else SuperappColors.Sans,
                            fontSize = if (content.monospace) 12.sp else 14.sp,
                            lineHeight = if (content.monospace) 18.sp else 21.sp,
                            color = SuperappColors.Ink,
                        )
                    }
                }
                val truncAt = content.truncatedAt
                if (truncAt != null) {
                    Text(
                        text = "Showing first ${formatFileBytes(truncAt)} of ${formatFileBytes(content.totalBytes)} · Tap Open for full file",
                        fontSize = 11.sp,
                        color = SuperappColors.InkMuted,
                    )
                }
            }
        }

        is FileViewerContentDto.Image -> {
            AndroidImageViewer(
                content = content,
                interactive = interactive,
            )
        }

        is FileViewerContentDto.Pdf -> {
            AndroidPdfViewer(
                panelId = panelId,
                content = content,
                interactive = interactive,
                store = store,
                modifier = modifier,
            )
        }

        is FileViewerContentDto.Media -> {
            AndroidMediaViewer(
                panelId = panelId,
                content = content,
                interactive = interactive,
                store = store,
            )
        }

        is FileViewerContentDto.Archive -> {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(8.dp))
                    .background(SuperappColors.InsetBg)
                    .padding(10.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Text(
                    text = "${content.formatLabel} · ${content.totalEntries} entries${if (content.truncated) " (showing first ${content.entries.size})" else ""}",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = SuperappColors.InkSecondary,
                )
                Spacer(modifier = Modifier.height(4.dp))
                content.entries.forEach { row ->
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            text = if (row.isDir && !row.path.endsWith("/")) "${row.path}/" else row.path,
                            fontFamily = SuperappColors.Mono,
                            fontSize = 11.sp,
                            color = if (row.isDir) SuperappColors.Ink else SuperappColors.InkSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        if (!row.isDir) {
                            Spacer(modifier = Modifier.width(8.dp))
                            Text(
                                text = formatFileBytes(row.sizeBytes),
                                fontFamily = SuperappColors.Mono,
                                fontSize = 10.sp,
                                color = SuperappColors.InkMuted,
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun AndroidImageViewer(
    content: FileViewerContentDto.Image,
    interactive: Boolean,
) {
    var bitmap by remember(content.localPath) { mutableStateOf<Bitmap?>(null) }
    var loadFailed by remember(content.localPath) { mutableStateOf(false) }
    var gestureScale by remember(content.localPath, content.fitMode, content.zoomPercent) {
        mutableFloatStateOf(
            if (content.fitMode == "zoom") (content.zoomPercent / 100f).coerceIn(0.25f, 4f) else 1f
        )
    }
    var panOffset by remember(content.localPath, content.fitMode, content.zoomPercent) {
        mutableStateOf(Offset.Zero)
    }

    LaunchedEffect(content.localPath) {
        loadFailed = false
        val decoded = withContext(Dispatchers.IO) {
            decodeSampledBitmap(content.localPath, maxDimPx = 2048)
        }
        bitmap = decoded
        loadFailed = decoded == null
    }

    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        val ratio = if (content.pixelWidth > 0 && content.pixelHeight > 0) {
            (content.pixelWidth.toFloat() / content.pixelHeight.toFloat()).coerceIn(0.35f, 3.0f)
        } else {
            4f / 3f
        }
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 160.dp, max = 560.dp)
                .aspectRatio(ratio, matchHeightConstraintsFirst = false)
                .clip(RoundedCornerShape(8.dp))
                .background(SuperappColors.InsetBg)
                .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(8.dp))
                .then(
                    if (interactive) {
                        Modifier.pointerInput(content.localPath) {
                            detectTransformGestures { _, pan, zoom, _ ->
                                val nextScale = (gestureScale * zoom).coerceIn(0.5f, 4f)
                                gestureScale = nextScale
                                panOffset = if (nextScale > 1.02f) panOffset + pan else Offset.Zero
                            }
                        }
                    } else {
                        Modifier
                    }
                ),
            contentAlignment = Alignment.Center,
        ) {
            val bmp = bitmap
            when {
                bmp != null -> {
                    Image(
                        bitmap = bmp.asImageBitmap(),
                        contentDescription = null,
                        contentScale = ContentScale.Fit,
                        modifier = Modifier
                            .fillMaxSize()
                            .graphicsLayer(
                                scaleX = gestureScale,
                                scaleY = gestureScale,
                                translationX = panOffset.x,
                                translationY = panOffset.y,
                            ),
                    )
                }
                loadFailed -> {
                    Text(
                        text = "Unable to decode image",
                        fontSize = 12.sp,
                        color = SuperappColors.Alert,
                    )
                }
                else -> {
                    Text(
                        text = "Loading image…",
                        fontSize = 12.sp,
                        color = SuperappColors.InkMuted,
                    )
                }
            }
        }
        Text(
            text = "${content.pixelWidth} × ${content.pixelHeight} px · ${(gestureScale * 100f).roundToInt()}%",
            fontFamily = SuperappColors.Mono,
            fontSize = 10.sp,
            color = SuperappColors.InkMuted,
        )
    }
}

@Composable
private fun AndroidPdfViewer(
    panelId: Long,
    content: FileViewerContentDto.Pdf,
    interactive: Boolean,
    store: CoreStore,
    modifier: Modifier = Modifier,
) {
    val scope = rememberCoroutineScope()
    var copyFeedback by remember(content.docId) { mutableStateOf<String?>(null) }

    Column(
        modifier = modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Text(
                    text = "Page ${(content.currentPage + 1).coerceAtMost(content.pageCount.coerceAtLeast(1))} / ${content.pageCount}",
                    fontFamily = SuperappColors.Mono,
                    fontSize = 11.sp,
                    color = SuperappColors.InkSecondary,
                )
                if (interactive && content.pageCount > 1) {
                    val prevPage = (content.currentPage - 1).coerceAtLeast(0)
                    val nextPage = (content.currentPage + 1).coerceAtMost(content.pageCount - 1)
                    Box(
                        modifier = Modifier
                            .clip(RoundedCornerShape(4.dp))
                            .border(1.dp, SuperappColors.Border, RoundedCornerShape(4.dp))
                            .background(SuperappColors.Surface)
                            .clickable(enabled = content.currentPage > 0) {
                                store.filesSetPdfPage(panelId, prevPage)
                            }
                            .padding(horizontal = 6.dp, vertical = 2.dp),
                    ) {
                        Text(
                            text = "‹ Prev",
                            fontSize = 10.sp,
                            color = if (content.currentPage > 0) SuperappColors.Ink else SuperappColors.InkMuted,
                        )
                    }
                    Box(
                        modifier = Modifier
                            .clip(RoundedCornerShape(4.dp))
                            .border(1.dp, SuperappColors.Border, RoundedCornerShape(4.dp))
                            .background(SuperappColors.Surface)
                            .clickable(enabled = content.currentPage + 1 < content.pageCount) {
                                store.filesSetPdfPage(panelId, nextPage)
                            }
                            .padding(horizontal = 6.dp, vertical = 2.dp),
                    ) {
                        Text(
                            text = "Next ›",
                            fontSize = 10.sp,
                            color = if (content.currentPage + 1 < content.pageCount) SuperappColors.Ink else SuperappColors.InkMuted,
                        )
                    }
                }
            }
            if (interactive && content.docId > 0L) {
                Box(
                    modifier = Modifier
                        .clip(RoundedCornerShape(5.dp))
                        .border(1.dp, SuperappColors.Border, RoundedCornerShape(5.dp))
                        .background(SuperappColors.Surface)
                        .clickable {
                            scope.launch {
                                val txt = withContext(Dispatchers.IO) {
                                    runCatching {
                                        CoreBridge.nativeCopyPdfPageText(
                                            content.docId,
                                            content.currentPage,
                                        )
                                    }.getOrNull()
                                }
                                if (!txt.isNullOrEmpty()) {
                                    store.copyTextToClipboard("PDF page text", txt)
                                    copyFeedback = "Copied page ${content.currentPage + 1} text"
                                } else {
                                    copyFeedback = "No selectable text on page ${content.currentPage + 1}"
                                }
                            }
                        }
                        .padding(horizontal = 8.dp, vertical = 4.dp),
                ) {
                    Text(
                        text = copyFeedback ?: "Copy page text",
                        fontSize = 11.sp,
                        color = SuperappColors.Ink,
                    )
                }
            }
        }

        val scaleFactor = if (content.fitMode == "zoom") {
            (content.zoomPercent / 100f).coerceIn(0.5f, 3.0f)
        } else {
            1f
        }

        BoxWithConstraints(
            modifier = if (interactive) {
                Modifier.fillMaxWidth().weight(1f)
            } else {
                Modifier.fillMaxWidth()
            },
        ) {
            val density = LocalDensity.current
            val baseWidthPx = with(density) { maxWidth.toPx() }.roundToInt().coerceAtLeast(320)
            val targetWidthPx = ((baseWidthPx * scaleFactor).roundToInt())
                .coerceIn(256, 2048)
                .let { ((it + 63) / 64) * 64 }

            val totalPages = content.pages.size
            if (totalPages == 0) {
                Text(
                    text = "Empty PDF document",
                    fontSize = 12.sp,
                    color = SuperappColors.InkMuted,
                )
            } else if (!interactive) {
                // Non-interactive Overview thumbnail: render ONLY the current page cleanly (zero LazyColumn/JNI work).
                val curIdx = content.currentPage.coerceIn(0, totalPages - 1)
                AndroidPdfPageCard(
                    panelId = panelId,
                    docId = content.docId,
                    pageIndex = curIdx,
                    dim = content.pages[curIdx],
                    targetWidthPx = targetWidthPx,
                    interactive = false,
                    store = store,
                )
            } else {
                // Real continuous-scroll `LazyColumn` over ALL pages: Compose only composes the
                // visible pages (~1-2), tracks `firstVisibleItemIndex` -> `currentPage`, and jumps
                // cleanly on explicit Prev/Next or internal PDF link `scrollRequestSeq` updates!
                val initialPage = content.currentPage.coerceIn(0, totalPages - 1)
                val lazyListState = rememberLazyListState(initialFirstVisibleItemIndex = initialPage)
                val latestCurrentPage by rememberUpdatedState(content.currentPage)
                var lastHandledScrollSeq by remember(content.docId) {
                    mutableStateOf(content.scrollRequestSeq)
                }

                LaunchedEffect(content.docId, content.scrollRequestSeq) {
                    if (content.scrollRequestSeq != lastHandledScrollSeq) {
                        lastHandledScrollSeq = content.scrollRequestSeq
                        val target = content.currentPage.coerceIn(0, totalPages - 1)
                        lazyListState.scrollToItem(target)
                    }
                }

                LaunchedEffect(lazyListState, content.docId, totalPages) {
                    snapshotFlow { lazyListState.firstVisibleItemIndex }
                        .distinctUntilChanged()
                        .collect { visIdx ->
                            if (visIdx in 0 until totalPages && visIdx != latestCurrentPage) {
                                store.filesSyncPdfVisiblePage(panelId, visIdx)
                            }
                        }
                }

                LazyColumn(
                    state = lazyListState,
                    modifier = Modifier.fillMaxSize(),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    items(count = totalPages, key = { pageIndex -> "${content.docId}:$pageIndex" }) { pageIndex ->
                        AndroidPdfPageCard(
                            panelId = panelId,
                            docId = content.docId,
                            pageIndex = pageIndex,
                            dim = content.pages[pageIndex],
                            targetWidthPx = targetWidthPx,
                            interactive = true,
                            store = store,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun AndroidPdfPageCard(
    panelId: Long,
    docId: Long,
    pageIndex: Int,
    dim: PdfPageDimDto,
    targetWidthPx: Int,
    interactive: Boolean,
    store: CoreStore,
) {
    var decoded by remember(docId, pageIndex, targetWidthPx) {
        mutableStateOf(FilesPlatformBridge.getCachedPdfPage(docId, pageIndex, targetWidthPx))
    }

    LaunchedEffect(docId, pageIndex, targetWidthPx, interactive) {
        // Never allocate JNI PDF bitmaps in non-interactive Overview zoom!
        if (!interactive || docId <= 0L) return@LaunchedEffect
        if (decoded != null) return@LaunchedEffect
        val page = withContext(Dispatchers.IO) {
            FilesPlatformBridge.renderPdfPageSingleFlight(docId, pageIndex, targetWidthPx)
        }
        decoded = page
    }

    val aspect = (dim.widthPt.coerceAtLeast(1).toFloat() / dim.heightPt.coerceAtLeast(1).toFloat())
        .coerceIn(0.3f, 3.0f)

    BoxWithConstraints(
        modifier = Modifier
            .fillMaxWidth()
            .aspectRatio(aspect)
            .clip(RoundedCornerShape(6.dp))
            .background(SuperappColors.Surface)
            .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(6.dp))
            .then(
                if (interactive) {
                    Modifier.clickable { store.filesSetPdfPage(panelId, pageIndex) }
                } else {
                    Modifier
                }
            ),
        contentAlignment = Alignment.Center,
    ) {
        val page = decoded
        if (page != null) {
            Image(
                bitmap = page.bitmap.asImageBitmap(),
                contentDescription = "PDF page ${pageIndex + 1}",
                contentScale = ContentScale.FillBounds,
                modifier = Modifier.fillMaxSize(),
            )
            if (interactive && page.links.isNotEmpty()) {
                val wPx = constraints.maxWidth.toFloat()
                val hPx = constraints.maxHeight.toFloat()
                val density = LocalDensity.current
                page.links.forEach { link ->
                    val leftPx = (link.left_bp / 10000f) * wPx
                    val topPx = (link.top_bp / 10000f) * hPx
                    val boxW = (((link.right_bp - link.left_bp).coerceAtLeast(100)) / 10000f) * wPx
                    val boxH = (((link.bottom_bp - link.top_bp).coerceAtLeast(100)) / 10000f) * hPx
                    val wDp = with(density) { boxW.toDp() }
                    val hDp = with(density) { boxH.toDp() }
                    Box(
                        modifier = Modifier
                            .align(Alignment.TopStart)
                            .offset { IntOffset(leftPx.roundToInt(), topPx.roundToInt()) }
                            .size(width = wDp, height = hDp)
                            .clickable {
                                link.target.Url?.let { url ->
                                    store.openExternalUrl(url, panelId)
                                } ?: link.target.Page?.let { targetPage ->
                                    store.filesSetPdfPage(panelId, targetPage)
                                }
                            },
                    )
                }
            }
        } else {
            Text(
                text = "Rendering page ${pageIndex + 1}…",
                fontSize = 11.sp,
                color = SuperappColors.InkMuted,
            )
        }
    }
}

@Composable
private fun AndroidMediaViewer(
    panelId: Long,
    content: FileViewerContentDto.Media,
    interactive: Boolean,
    store: CoreStore,
) {
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        if (content.isVideo) {
            val aspect = if (content.aspectW != null && content.aspectH != null && content.aspectH > 0) {
                (content.aspectW.toFloat() / content.aspectH.toFloat()).coerceIn(0.4f, 3.0f)
            } else {
                16f / 9f
            }
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .aspectRatio(aspect)
                    .clip(RoundedCornerShape(8.dp))
                    .background(SuperappColors.Ink)
                    .border(1.dp, SuperappColors.Border, RoundedCornerShape(8.dp)),
                contentAlignment = Alignment.Center,
            ) {
                // Keep `AndroidEmbeddedExternalSurface` (TextureView-backed) attached during Overview
                // zoom so video frames remain visible at 120 FPS without turning into a black box.
                AndroidEmbeddedExternalSurface(
                    modifier = Modifier.fillMaxSize(),
                ) {
                    onSurface { surface, _, _ ->
                        store.filesMediaCoordinator.attachSurface(panelId, surface)
                        surface.onDestroyed {
                            store.filesMediaCoordinator.detachSurface(panelId, surface)
                        }
                    }
                }
                if (!content.playing) {
                    Box(
                        modifier = Modifier
                            .clip(RoundedCornerShape(20.dp))
                            .background(SuperappColors.PillTranslucentLight)
                            .then(
                                if (interactive) {
                                    Modifier.clickable {
                                        store.runPanelAction(panelId, "files.media_toggle")
                                    }
                                } else {
                                    Modifier
                                }
                            )
                            .padding(horizontal = 14.dp, vertical = 7.dp),
                    ) {
                        Text(
                            text = "Play",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = SuperappColors.Ink,
                        )
                    }
                }
            }
        }

        // Monochrome playback bar & scrubbable hairline strip
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(8.dp))
                .background(SuperappColors.InsetBg)
                .border(1.dp, SuperappColors.BorderSubtle, RoundedCornerShape(8.dp))
                .padding(horizontal = 10.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                modifier = Modifier
                    .clip(RoundedCornerShape(6.dp))
                    .background(if (content.playing) SuperappColors.Ink else SuperappColors.Surface)
                    .border(1.dp, SuperappColors.BorderFocused, RoundedCornerShape(6.dp))
                    .then(
                        if (interactive) {
                            Modifier.clickable {
                                store.runPanelAction(panelId, "files.media_toggle")
                            }
                        } else {
                            Modifier
                        }
                    )
                    .padding(horizontal = 10.dp, vertical = 5.dp),
            ) {
                Text(
                    text = if (content.playing) "Pause" else "Play",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = if (content.playing) SuperappColors.InkInverse else SuperappColors.Ink,
                )
            }

            val dur = (content.durationMs ?: 0L).coerceAtLeast(1L)
            var dragProgress by remember(panelId, content.mediaId) { mutableStateOf<Float?>(null) }
            val progress = (dragProgress ?: (content.positionMs.toFloat() / dur.toFloat())).coerceIn(0f, 1f)
            Box(
                modifier = Modifier
                    .weight(1f)
                    .height(24.dp)
                    .then(
                        if (interactive && content.durationMs != null && content.durationMs > 0L) {
                            Modifier
                                .pointerInput(panelId, content.mediaId, content.durationMs) {
                                    detectTapGestures { offset ->
                                        val frac = (offset.x / size.width.toFloat().coerceAtLeast(1f))
                                            .coerceIn(0f, 1f)
                                        store.filesSeekMedia(
                                            panelId,
                                            (frac * content.durationMs.toFloat()).toLong(),
                                        )
                                    }
                                }
                                .pointerInput(panelId, content.mediaId, content.durationMs) {
                                    var lastSeekSentMs = 0L
                                    detectHorizontalDragGestures(
                                        onDragStart = { offset ->
                                            val frac = (offset.x / size.width.toFloat().coerceAtLeast(1f))
                                                .coerceIn(0f, 1f)
                                            dragProgress = frac
                                            lastSeekSentMs = android.os.SystemClock.uptimeMillis()
                                            store.filesSeekMedia(
                                                panelId,
                                                (frac * content.durationMs.toFloat()).toLong(),
                                            )
                                        },
                                        onHorizontalDrag = { change, _ ->
                                            change.consume()
                                            val frac = (change.position.x / size.width.toFloat().coerceAtLeast(1f))
                                                .coerceIn(0f, 1f)
                                            dragProgress = frac
                                            val now = android.os.SystemClock.uptimeMillis()
                                            if (now - lastSeekSentMs >= 50L) {
                                                lastSeekSentMs = now
                                                store.filesSeekMedia(
                                                    panelId,
                                                    (frac * content.durationMs.toFloat()).toLong(),
                                                )
                                            }
                                        },
                                        onDragEnd = {
                                            dragProgress?.let { frac ->
                                                store.filesSeekMedia(
                                                    panelId,
                                                    (frac * content.durationMs.toFloat()).toLong(),
                                                )
                                            }
                                            dragProgress = null
                                        },
                                        onDragCancel = {
                                            dragProgress = null
                                        },
                                    )
                                }
                        } else {
                            Modifier
                        }
                    ),
                contentAlignment = Alignment.CenterStart,
            ) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(3.dp)
                        .clip(RoundedCornerShape(2.dp))
                        .background(SuperappColors.Border),
                ) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth(progress)
                            .height(3.dp)
                            .background(SuperappColors.Ink),
                    )
                }
            }

            Text(
                text = "${formatMediaTime(content.positionMs)} / ${content.durationMs?.let { formatMediaTime(it) } ?: "--:--"}",
                fontFamily = SuperappColors.Mono,
                fontSize = 10.sp,
                color = SuperappColors.InkSecondary,
            )
        }

        val err = content.error
        if (!err.isNullOrBlank()) {
            Text(
                text = err,
                fontSize = 11.sp,
                color = SuperappColors.Alert,
            )
        }
    }
}

private fun decodeSampledBitmap(path: String, maxDimPx: Int): Bitmap? {
    val file = File(path)
    if (!file.exists()) return null
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeFile(path, bounds)
    if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
    var sample = 1
    while ((bounds.outWidth / sample) > maxDimPx || (bounds.outHeight / sample) > maxDimPx) {
        sample *= 2
    }
    val opts = BitmapFactory.Options().apply { inSampleSize = sample }
    return runCatching { BitmapFactory.decodeFile(path, opts) }.getOrNull()
}

private fun formatFileBytes(bytes: Long): String = when {
    bytes < 1024L -> "$bytes B"
    bytes < 1024L * 1024L -> "%.1f KB".format(bytes / 1024.0)
    bytes < 1024L * 1024L * 1024L -> "%.1f MB".format(bytes / (1024.0 * 1024.0))
    else -> "%.2f GB".format(bytes / (1024.0 * 1024.0 * 1024.0))
}

private fun formatMediaTime(ms: Long): String {
    val secs = (ms / 1000L).coerceAtLeast(0L)
    val mins = secs / 60L
    val rem = secs % 60L
    return "%d:%02d".format(mins, rem)
}
