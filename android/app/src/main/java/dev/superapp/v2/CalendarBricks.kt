/**
 * Native Jetpack Compose spatial Calendar bricks (`TimeGridBrick`, `MonthGridBrick`, `TimeTracksBrick`)
 * for Samsung Galaxy Fold 8 (Cover `1×4u` & Inner `2×4u`), strictly monochrome with surgical Vermilion
 * (`#D9381E`) now-line / stale alerts and tiny Signal Blue (`#1A56DB`) needs-reply dot.
 */
package dev.superapp.v2

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectDragGesturesAfterLongPress
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.roundToInt

private const val GRID_HOUR_DP = 46f
private const val GRID_GUTTER_DP = 40f

private data class GridDragPreview(
    val colIdx: Int,
    val date: String,
    val startMin: Int,
    val endMin: Int,
    val label: String,
)

private fun snapPxTo15Min(yPx: Float, hourPx: Float): Int {
    if (hourPx <= 0.5f) return 0
    val rawMins = (yPx / hourPx) * 60f
    return ((rawMins / 15f).roundToInt() * 15).coerceIn(0, 24 * 60)
}

private fun formatHmMin(min: Int): String {
    val clamped = min.coerceIn(0, 24 * 60)
    return "%02d:%02d".format(clamped / 60, clamped % 60)
}

@Composable
internal fun TimeGridBrick(
    panelId: Long,
    model: TimeGridModelDto,
    isCoverMode: Boolean,
    interactive: Boolean,
    store: CoreStore,
) {
    val visibleDays = remember(model.days, isCoverMode) {
        if (isCoverMode && model.days.size > 3) {
            val focusIdx = model.days.indexOfFirst { it.isSelected || it.isToday }.coerceAtLeast(0)
            val start = (focusIdx - 1).coerceIn(0, (model.days.size - 3).coerceAtLeast(0))
            model.days.subList(start, (start + 3).coerceAtMost(model.days.size))
                .mapIndexed { idx, d -> (start + idx) to d }
        } else {
            model.days.mapIndexed { idx, d -> idx to d }
        }
    }
    val dayCount = visibleDays.size.coerceAtLeast(1)

    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        if (model.statusLine.isNotEmpty()) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = model.statusLine,
                    fontFamily = SuperappColors.Mono,
                    fontSize = 10.5.sp,
                    color = SuperappColors.InkMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (model.loading) {
                    Text(
                        text = "Loading…",
                        fontFamily = SuperappColors.Mono,
                        fontSize = 10.sp,
                        color = SuperappColors.InkSecondary,
                    )
                }
            }
        }

        // Day headers
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .border(0.dp, Color.Transparent)
                .padding(bottom = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier.width(GRID_GUTTER_DP.dp),
                contentAlignment = Alignment.CenterStart,
            ) {
                Text(
                    text = shortZoneLabel(model.displayZone),
                    fontFamily = SuperappColors.Mono,
                    fontSize = 9.sp,
                    color = SuperappColors.InkMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            for ((_, day) in visibleDays) {
                Row(
                    modifier = Modifier
                        .weight(1f)
                        .then(
                            if (interactive) {
                                Modifier.clickable { store.calendarSelectDate(panelId, day.date) }
                            } else {
                                Modifier
                            },
                        )
                        .padding(vertical = 2.dp),
                    horizontalArrangement = Arrangement.Center,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = day.weekdayShort,
                        fontSize = 10.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = if (day.isToday || day.isSelected) SuperappColors.Ink else SuperappColors.InkMuted,
                    )
                    Spacer(modifier = Modifier.width(4.dp))
                    Box(
                        modifier = Modifier
                            .clip(CircleShape)
                            .background(
                                when {
                                    day.isToday -> SuperappColors.Ink
                                    day.isSelected -> SuperappColors.CursorBg
                                    else -> Color.Transparent
                                },
                            )
                            .padding(horizontal = 6.dp, vertical = 1.dp),
                    ) {
                        Text(
                            text = day.dayNum,
                            fontFamily = SuperappColors.Mono,
                            fontSize = 11.sp,
                            fontWeight = if (day.isToday) FontWeight.SemiBold else FontWeight.Normal,
                            color = if (day.isToday) SuperappColors.InkInverse else SuperappColors.Ink,
                        )
                    }
                }
            }
        }

        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(1.dp)
                .background(SuperappColors.Border),
        )

        // All-day strip
        if (model.allDayItems.isNotEmpty()) {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                for (item in model.allDayItems) {
                    val shape = RoundedCornerShape(4.dp)
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = GRID_GUTTER_DP.dp)
                            .clip(shape)
                            .background(if (item.isSelected) SuperappColors.Ink else SuperappColors.InsetBg)
                            .border(1.dp, if (item.isSelected) SuperappColors.Ink else SuperappColors.Border, shape)
                            .then(
                                if (interactive) {
                                    Modifier.clickable { store.calendarSelectEvent(panelId, item.eventId) }
                                } else {
                                    Modifier
                                },
                            )
                            .padding(horizontal = 6.dp, vertical = 3.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        if (item.needsReply) {
                            Box(
                                modifier = Modifier
                                    .size(5.dp)
                                    .clip(CircleShape)
                                    .background(SuperappColors.Signal),
                            )
                        }
                        Text(
                            text = item.title,
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Medium,
                            color = if (item.isSelected) SuperappColors.InkInverse else SuperappColors.Ink,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }

        // 24-hour spatial grid
        val totalHeightDp = (GRID_HOUR_DP * 24f).dp
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(totalHeightDp),
        ) {
            // Left hour gutter
            Box(
                modifier = Modifier
                    .width(GRID_GUTTER_DP.dp)
                    .fillMaxHeight(),
            ) {
                for (h in 1 until 24) {
                    Text(
                        text = "%02d:00".format(h),
                        fontFamily = SuperappColors.Mono,
                        fontSize = 9.sp,
                        color = SuperappColors.InkMuted,
                        modifier = Modifier
                            .offset(y = (h * GRID_HOUR_DP - 6f).dp)
                            .padding(end = 4.dp),
                    )
                }
            }

            // Day columns
            var dragPreview by remember(panelId) { mutableStateOf<GridDragPreview?>(null) }
            val density = LocalDensity.current
            val hourPx = with(density) { GRID_HOUR_DP.dp.toPx() }
            BoxWithConstraints(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxHeight(),
            ) {
                val colWidthDp = maxWidth / dayCount
                val colWidthPx = with(density) { colWidthDp.toPx() }.coerceAtLeast(1f)
                Row(modifier = Modifier.fillMaxSize()) {
                    for ((visIdx, pair) in visibleDays.withIndex()) {
                        val (origColIdx, day) = pair
                        val colBlocks = model.blocks.filter { it.col == origColIdx }
                        Box(
                            modifier = Modifier
                                .width(colWidthDp)
                                .fillMaxHeight()
                                .background(
                                    if (day.isWeekend) SuperappColors.InsetBg.copy(alpha = 0.45f) else Color.Transparent,
                                )
                                .then(
                                    if (interactive) {
                                        Modifier
                                            .pointerInput(panelId, day.date, hourPx) {
                                                detectTapGestures { offset ->
                                                    val sMin = (snapPxTo15Min(offset.y, hourPx) / 15 * 15)
                                                        .coerceIn(0, 23 * 60 + 30)
                                                    store.calendarGridDragCreate(
                                                        panelId,
                                                        day.date,
                                                        sMin,
                                                        (sMin + 30).coerceAtMost(24 * 60),
                                                    )
                                                }
                                            }
                                            .pointerInput(panelId, day.date, origColIdx, hourPx) {
                                                var anchorMin = 0
                                                var curY = 0f
                                                detectDragGestures(
                                                    onDragStart = { startOffset ->
                                                        curY = startOffset.y
                                                        anchorMin = snapPxTo15Min(startOffset.y, hourPx)
                                                            .coerceIn(0, 23 * 60 + 30)
                                                        val endMin = (anchorMin + 30).coerceAtMost(24 * 60)
                                                        dragPreview = GridDragPreview(
                                                            colIdx = origColIdx,
                                                            date = day.date,
                                                            startMin = anchorMin,
                                                            endMin = endMin,
                                                            label = "${formatHmMin(anchorMin)}–${formatHmMin(endMin)}",
                                                        )
                                                    },
                                                    onDrag = { change, dragAmount ->
                                                        change.consume()
                                                        curY += dragAmount.y
                                                        val snapped = snapPxTo15Min(curY, hourPx)
                                                        val (s, e) = if (snapped >= anchorMin) {
                                                            anchorMin to snapped.coerceAtLeast(anchorMin + 30).coerceAtMost(24 * 60)
                                                        } else {
                                                            snapped to anchorMin.coerceAtLeast(snapped + 30).coerceAtMost(24 * 60)
                                                        }
                                                        val prev = dragPreview
                                                        if (prev == null || prev.startMin != s || prev.endMin != e) {
                                                            dragPreview = GridDragPreview(
                                                                colIdx = origColIdx,
                                                                date = day.date,
                                                                startMin = s,
                                                                endMin = e,
                                                                label = "${formatHmMin(s)}–${formatHmMin(e)}",
                                                            )
                                                        }
                                                    },
                                                    onDragEnd = {
                                                        val done = dragPreview
                                                        dragPreview = null
                                                        if (done != null) {
                                                            store.calendarGridDragCreate(
                                                                panelId,
                                                                done.date,
                                                                done.startMin,
                                                                done.endMin,
                                                            )
                                                        }
                                                    },
                                                    onDragCancel = { dragPreview = null },
                                                )
                                            }
                                    } else {
                                        Modifier
                                    },
                                ),
                        ) {
                            // Vertical hairline + horizontal hour hairlines
                            Box(
                                modifier = Modifier
                                    .width(1.dp)
                                    .fillMaxHeight()
                                    .background(SuperappColors.BorderSubtle),
                            )
                            for (h in 0 until 24) {
                                Box(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .height(1.dp)
                                        .offset(y = (h * GRID_HOUR_DP).dp)
                                        .background(SuperappColors.BorderSubtle),
                                )
                            }

                            // Event blocks
                            for (blk in colBlocks) {
                                val topDp = (blk.startMin / 60f) * GRID_HOUR_DP
                                val durMins = (blk.endMin - blk.startMin).coerceAtLeast(15)
                                val hDp = ((durMins / 60f) * GRID_HOUR_DP).coerceAtLeast(22f)
                                val lanes = blk.laneCount.coerceAtLeast(1)
                                val laneW = colWidthDp / lanes
                                val leftDp = laneW * blk.lane
                                val shape = RoundedCornerShape(5.dp)

                                Box(
                                    modifier = Modifier
                                        .offset(x = leftDp, y = topDp.dp)
                                        .width(laneW)
                                        .height(hDp.dp)
                                        .padding(horizontal = 1.5.dp, vertical = 1.dp)
                                        .clip(shape)
                                        .background(
                                            when {
                                                blk.isSelected -> SuperappColors.Ink
                                                blk.isDraft -> SuperappColors.Ink.copy(alpha = 0.07f)
                                                blk.isPrimaryCal -> SuperappColors.Surface
                                                else -> SuperappColors.InsetBg
                                            },
                                        )
                                        .border(
                                            if (blk.isDraft) 1.5.dp else 1.dp,
                                            if (blk.isSelected || blk.isDraft) SuperappColors.Ink else SuperappColors.Border,
                                            shape,
                                        )
                                        .then(
                                            if (interactive) {
                                                val baseMod = Modifier.clickable {
                                                    store.calendarSelectEvent(panelId, blk.eventId)
                                                }
                                                if (blk.canDrag) {
                                                    baseMod.pointerInput(
                                                        panelId,
                                                        blk.eventId,
                                                        blk.startMin,
                                                        blk.endMin,
                                                        visIdx,
                                                        visibleDays,
                                                        hourPx,
                                                        colWidthPx,
                                                    ) {
                                                        var totalDx = 0f
                                                        var totalDy = 0f
                                                        detectDragGesturesAfterLongPress(
                                                            onDragStart = {
                                                                totalDx = 0f
                                                                totalDy = 0f
                                                                dragPreview = GridDragPreview(
                                                                    colIdx = origColIdx,
                                                                    date = day.date,
                                                                    startMin = blk.startMin,
                                                                    endMin = blk.endMin,
                                                                    label = "${formatHmMin(blk.startMin)}–${formatHmMin(blk.endMin)}",
                                                                )
                                                            },
                                                            onDrag = { change, dragAmount ->
                                                                change.consume()
                                                                totalDx += dragAmount.x
                                                                totalDy += dragAmount.y
                                                                val deltaMins = ((totalDy / hourPx) * 60f / 15f).roundToInt() * 15
                                                                val newStart = (blk.startMin + deltaMins)
                                                                    .coerceIn(0, (24 * 60 - durMins).coerceAtLeast(0))
                                                                val newEnd = (newStart + durMins).coerceAtMost(24 * 60)
                                                                val colShift = (totalDx / colWidthPx).roundToInt()
                                                                val targetVisIdx = (visIdx + colShift).coerceIn(0, visibleDays.lastIndex)
                                                                val (targetOrigCol, targetDay) = visibleDays[targetVisIdx]
                                                                val prev = dragPreview
                                                                if (prev == null || prev.colIdx != targetOrigCol || prev.startMin != newStart || prev.endMin != newEnd) {
                                                                    dragPreview = GridDragPreview(
                                                                        colIdx = targetOrigCol,
                                                                        date = targetDay.date,
                                                                        startMin = newStart,
                                                                        endMin = newEnd,
                                                                        label = "${formatHmMin(newStart)}–${formatHmMin(newEnd)}",
                                                                    )
                                                                }
                                                            },
                                                            onDragEnd = {
                                                                val done = dragPreview
                                                                dragPreview = null
                                                                if (done != null && (done.date != day.date || done.startMin != blk.startMin || done.endMin != blk.endMin)) {
                                                                    store.calendarGridDragReschedule(
                                                                        panelId,
                                                                        blk.eventId,
                                                                        done.date,
                                                                        done.startMin,
                                                                        done.endMin,
                                                                    )
                                                                }
                                                            },
                                                            onDragCancel = { dragPreview = null },
                                                        )
                                                    }
                                                } else {
                                                    baseMod
                                                }
                                            } else {
                                                Modifier
                                            },
                                        ),
                                ) {
                                    Row(modifier = Modifier.fillMaxSize()) {
                                        Box(
                                            modifier = Modifier
                                                .width(3.dp)
                                                .fillMaxHeight()
                                                .background(
                                                    when {
                                                        blk.isSelected -> SuperappColors.InkInverse
                                                        blk.isPrimaryCal -> SuperappColors.Ink
                                                        else -> SuperappColors.InkMuted
                                                    },
                                                ),
                                        )
                                        Column(
                                            modifier = Modifier
                                                .weight(1f)
                                                .padding(horizontal = 4.dp, vertical = 2.dp),
                                        ) {
                                            Row(
                                                verticalAlignment = Alignment.CenterVertically,
                                                horizontalArrangement = Arrangement.spacedBy(3.dp),
                                            ) {
                                                if (blk.needsReply) {
                                                    Box(
                                                        modifier = Modifier
                                                            .size(5.dp)
                                                            .clip(CircleShape)
                                                            .background(SuperappColors.Signal),
                                                    )
                                                }
                                                Text(
                                                    text = blk.title,
                                                    fontSize = 11.sp,
                                                    fontWeight = FontWeight.Medium,
                                                    color = when {
                                                        blk.isSelected -> SuperappColors.InkInverse
                                                        blk.declined -> SuperappColors.InkMuted
                                                        else -> SuperappColors.Ink
                                                    },
                                                    maxLines = 1,
                                                    overflow = TextOverflow.Ellipsis,
                                                )
                                            }
                                            if (hDp >= 34f) {
                                                val sub = if (blk.videoProvider != null) {
                                                    "${blk.timeLabel} · ${blk.videoProvider}"
                                                } else {
                                                    blk.timeLabel
                                                }
                                                Text(
                                                    text = sub,
                                                    fontFamily = SuperappColors.Mono,
                                                    fontSize = 9.sp,
                                                    color = if (blk.isSelected) {
                                                        SuperappColors.InkInverse.copy(alpha = 0.78f)
                                                    } else {
                                                        SuperappColors.InkMuted
                                                    },
                                                    maxLines = 1,
                                                    overflow = TextOverflow.Ellipsis,
                                                )
                                            }
                                        }
                                    }

                                    // Bottom-edge 15-min duration resize handle on writable events
                                    if (interactive && blk.canDrag && hDp >= 26f) {
                                        Box(
                                            modifier = Modifier
                                                .align(Alignment.BottomCenter)
                                                .fillMaxWidth()
                                                .height(10.dp)
                                                .pointerInput(
                                                    panelId,
                                                    blk.eventId,
                                                    blk.startMin,
                                                    blk.endMin,
                                                    day.date,
                                                    hourPx,
                                                ) {
                                                    var totalDy = 0f
                                                    detectDragGestures(
                                                        onDragStart = {
                                                            totalDy = 0f
                                                            dragPreview = GridDragPreview(
                                                                colIdx = origColIdx,
                                                                date = day.date,
                                                                startMin = blk.startMin,
                                                                endMin = blk.endMin,
                                                                label = "${formatHmMin(blk.startMin)}–${formatHmMin(blk.endMin)}",
                                                            )
                                                        },
                                                        onDrag = { change, dragAmount ->
                                                            change.consume()
                                                            totalDy += dragAmount.y
                                                            val deltaMins = ((totalDy / hourPx) * 60f / 15f).roundToInt() * 15
                                                            val newEnd = (blk.endMin + deltaMins)
                                                                .coerceIn((blk.startMin + 15).coerceAtMost(24 * 60), 24 * 60)
                                                            val prev = dragPreview
                                                            if (prev == null || prev.endMin != newEnd) {
                                                                dragPreview = GridDragPreview(
                                                                    colIdx = origColIdx,
                                                                    date = day.date,
                                                                    startMin = blk.startMin,
                                                                    endMin = newEnd,
                                                                    label = "${formatHmMin(blk.startMin)}–${formatHmMin(newEnd)}",
                                                                )
                                                            }
                                                        },
                                                        onDragEnd = {
                                                            val done = dragPreview
                                                            dragPreview = null
                                                            if (done != null && done.endMin != blk.endMin) {
                                                                store.calendarGridDragReschedule(
                                                                    panelId,
                                                                    blk.eventId,
                                                                    day.date,
                                                                    blk.startMin,
                                                                    done.endMin,
                                                                )
                                                            }
                                                        },
                                                        onDragCancel = { dragPreview = null },
                                                    )
                                                },
                                        )
                                    }
                                }
                            }

                            // Live 15-min snapped drag ghost overlay
                            val preview = dragPreview
                            if (preview != null && preview.colIdx == origColIdx) {
                                val gTop = (preview.startMin / 60f) * GRID_HOUR_DP
                                val gH = (((preview.endMin - preview.startMin).coerceAtLeast(15) / 60f) * GRID_HOUR_DP)
                                    .coerceAtLeast(18f)
                                Box(
                                    modifier = Modifier
                                        .offset(x = 2.dp, y = gTop.dp)
                                        .width((colWidthDp - 4.dp).coerceAtLeast(8.dp))
                                        .height(gH.dp)
                                        .clip(RoundedCornerShape(5.dp))
                                        .background(SuperappColors.Ink.copy(alpha = 0.12f))
                                        .border(1.dp, SuperappColors.Ink, RoundedCornerShape(5.dp))
                                        .padding(horizontal = 4.dp, vertical = 2.dp),
                                ) {
                                    Text(
                                        text = preview.label,
                                        fontFamily = SuperappColors.Mono,
                                        fontSize = 9.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = SuperappColors.Ink,
                                        maxLines = 1,
                                    )
                                }
                            }

                            // Surgical Vermilion live Now-Line ONLY on today's column
                            if (model.nowCol == origColIdx && model.nowMin != null) {
                                val nowY = (model.nowMin / 60f) * GRID_HOUR_DP
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .offset(y = (nowY - 3f).dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Box(
                                        modifier = Modifier
                                            .size(6.dp)
                                            .clip(CircleShape)
                                            .background(SuperappColors.Alert),
                                    )
                                    Box(
                                        modifier = Modifier
                                            .weight(1f)
                                            .height(1.5.dp)
                                            .background(SuperappColors.Alert),
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
internal fun MonthGridBrick(
    panelId: Long,
    model: MonthGridModelDto,
    interactive: Boolean,
    store: CoreStore,
) {
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        if (model.statusLine.isNotEmpty()) {
            Text(
                text = model.statusLine,
                fontFamily = SuperappColors.Mono,
                fontSize = 10.5.sp,
                color = SuperappColors.InkMuted,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }

        // Monday-first weekday headers
        Row(modifier = Modifier.fillMaxWidth()) {
            for (wd in listOf("MON", "TUE", "WED", "THU", "FRI", "SAT", "SUN")) {
                Box(
                    modifier = Modifier.weight(1f),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = wd,
                        fontFamily = SuperappColors.Mono,
                        fontSize = 9.5.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = SuperappColors.InkMuted,
                    )
                }
            }
        }

        // 6-week matrix
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .border(1.dp, SuperappColors.BorderSubtle),
        ) {
            val weeks = model.cells.chunked(7)
            for (week in weeks) {
                Row(modifier = Modifier.fillMaxWidth()) {
                    for (cell in week) {
                        Column(
                            modifier = Modifier
                                .weight(1f)
                                .height(78.dp)
                                .border(0.5.dp, SuperappColors.BorderSubtle)
                                .background(
                                    when {
                                        cell.isSelected -> SuperappColors.CursorBg
                                        !cell.inMonth -> SuperappColors.InsetBg.copy(alpha = 0.65f)
                                        cell.isWeekend -> SuperappColors.InsetBg.copy(alpha = 0.35f)
                                        else -> SuperappColors.Surface
                                    },
                                )
                                .then(
                                    if (interactive) {
                                        Modifier.clickable { store.calendarSelectDate(panelId, cell.date) }
                                    } else {
                                        Modifier
                                    },
                                )
                                .padding(4.dp),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Box(
                                modifier = Modifier
                                    .clip(CircleShape)
                                    .background(if (cell.isToday) SuperappColors.Ink else Color.Transparent)
                                    .padding(horizontal = 5.dp, vertical = 1.dp),
                            ) {
                                Text(
                                    text = cell.dayNum.toString(),
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 10.sp,
                                    fontWeight = if (cell.isToday) FontWeight.SemiBold else FontWeight.Normal,
                                    color = when {
                                        cell.isToday -> SuperappColors.InkInverse
                                        !cell.inMonth -> SuperappColors.InkMuted
                                        else -> SuperappColors.Ink
                                    },
                                )
                            }
                            for (chip in cell.events.take(2)) {
                                Box(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .clip(RoundedCornerShape(3.dp))
                                        .background(
                                            if (chip.isSelected) SuperappColors.Ink else SuperappColors.InsetBg,
                                        )
                                        .then(
                                            if (interactive) {
                                                Modifier.clickable {
                                                    store.calendarSelectEvent(panelId, chip.eventId)
                                                }
                                            } else {
                                                Modifier
                                            },
                                        )
                                        .padding(horizontal = 3.dp, vertical = 1.dp),
                                ) {
                                    Text(
                                        text = chip.title,
                                        fontSize = 9.5.sp,
                                        color = if (chip.isSelected) SuperappColors.InkInverse else SuperappColors.Ink,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }
                            if (cell.overflowCount > 0) {
                                Text(
                                    text = "+${cell.overflowCount}",
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 9.sp,
                                    color = SuperappColors.InkMuted,
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun TimeTracksBrick(
    panelId: Long,
    model: TimeTracksModelDto,
    interactive: Boolean,
    store: CoreStore,
) {
    val winStart = model.windowStartMin
    val winEnd = model.windowEndMin.coerceAtLeast(winStart + 60)
    val winSpan = (winEnd - winStart).toFloat()
    var inspectedBusy by remember(panelId, model.date) { mutableStateOf<Pair<String, TrackBusyBlockDto>?>(null) }

    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Text(
            text = "${model.date} · ${formatHm(model.selectedStartMin)}–${formatHm(model.selectedStartMin + model.durationMins)} · ${model.coverageSummary}",
            fontFamily = SuperappColors.Mono,
            fontSize = 11.sp,
            color = SuperappColors.InkSecondary,
        )

        if (model.stale) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(6.dp))
                    .background(SuperappColors.AlertSoft)
                    .padding(horizontal = 10.dp, vertical = 6.dp),
            ) {
                Text(
                    text = "Availability is older than 5 minutes — refresh before committing.",
                    fontSize = 11.5.sp,
                    color = SuperappColors.Alert,
                )
            }
        }

        if (model.overlapWarnings.isNotEmpty()) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(6.dp))
                    .background(SuperappColors.InsetBg)
                    .padding(horizontal = 10.dp, vertical = 6.dp),
            ) {
                Text(
                    text = model.overlapWarnings.joinToString(" · "),
                    fontSize = 11.5.sp,
                    color = SuperappColors.Ink,
                )
            }
        }

        // Participant FreeBusy tracks (`You` + guests)
        Column(
            modifier = Modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            for (track in model.tracks) {
                val isUnknown = track.coverage != "checked"
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(3.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            text = if (track.optional) "${track.label} (opt)" else track.label,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            color = SuperappColors.Ink,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = track.detail,
                            fontFamily = SuperappColors.Mono,
                            fontSize = 9.5.sp,
                            color = if (isUnknown) SuperappColors.Alert else SuperappColors.InkMuted,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    BoxWithConstraints(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(28.dp)
                            .clip(RoundedCornerShape(6.dp))
                            .background(if (isUnknown) SuperappColors.AlertSoft else SuperappColors.InsetBg)
                            .border(
                                1.dp,
                                if (isUnknown) SuperappColors.Alert.copy(alpha = 0.45f) else SuperappColors.BorderSubtle,
                                RoundedCornerShape(6.dp),
                            ),
                    ) {
                        val barW = maxWidth
                        val density = LocalDensity.current
                        val barWPx = with(density) { barW.toPx() }.coerceAtLeast(1f)
                        val maxStartMin = (winEnd - model.durationMins).coerceAtLeast(winStart)
                        fun scrubAtX(xPx: Float): Int {
                            val frac = (xPx / barWPx).coerceIn(0f, 1f)
                            val rawMin = winStart + (frac * winSpan).toInt()
                            return ((rawMin / 15) * 15).coerceIn(winStart, maxStartMin)
                        }

                        // Interactive tap & horizontal drag scrubbing across the ENTIRE window!
                        if (interactive) {
                            Box(
                                modifier = Modifier
                                    .fillMaxSize()
                                    .pointerInput(panelId, winStart, winEnd, model.durationMins, barWPx) {
                                        detectTapGestures { offset ->
                                            store.calendarTracksSelectSlot(panelId, scrubAtX(offset.x))
                                        }
                                    }
                                    .pointerInput(panelId, winStart, winEnd, model.durationMins, barWPx) {
                                        var curX = 0f
                                        var lastEmitted = -1
                                        detectHorizontalDragGestures(
                                            onDragStart = { startOffset ->
                                                curX = startOffset.x
                                                val s = scrubAtX(curX)
                                                lastEmitted = s
                                                store.calendarTracksSelectSlot(panelId, s)
                                            },
                                            onHorizontalDrag = { change, dragAmount ->
                                                change.consume()
                                                curX += dragAmount
                                                val s = scrubAtX(curX)
                                                if (s != lastEmitted) {
                                                    lastEmitted = s
                                                    store.calendarTracksSelectSlot(panelId, s)
                                                }
                                            },
                                        )
                                    },
                            )
                        }

                        // Render KNOWN busy periods even on partial-error tracks so known meetings are NEVER hidden!
                        if (track.busy.isNotEmpty()) {
                            for (blk in track.busy) {
                                if (blk.endMin <= winStart || blk.startMin >= winEnd) continue
                                val s = blk.startMin.coerceIn(winStart, winEnd)
                                val e = blk.endMin.coerceIn(s + 1, winEnd)
                                val leftFrac = (s - winStart) / winSpan
                                val widthFrac = ((e - s) / winSpan).coerceAtLeast(0.02f)
                                Box(
                                    modifier = Modifier
                                        .offset(x = barW * leftFrac)
                                        .width(barW * widthFrac)
                                        .fillMaxHeight()
                                        .padding(vertical = 3.dp)
                                        .clip(RoundedCornerShape(4.dp))
                                        .background(SuperappColors.Ink.copy(alpha = 0.22f))
                                        .border(1.dp, SuperappColors.Ink.copy(alpha = 0.40f), RoundedCornerShape(4.dp))
                                        .then(
                                            if (interactive) {
                                                Modifier.clickable { inspectedBusy = track.label to blk }
                                            } else {
                                                Modifier
                                            },
                                        ),
                                )
                            }
                        }
                        if (isUnknown && track.busy.isEmpty()) {
                            Box(
                                modifier = Modifier
                                    .fillMaxSize()
                                    .padding(horizontal = 8.dp),
                                contentAlignment = Alignment.CenterStart,
                            ) {
                                Text(
                                    text = if (track.coverage == "error") "Error — unknown" else "Unknown — not checked",
                                    fontFamily = SuperappColors.Mono,
                                    fontSize = 9.5.sp,
                                    color = SuperappColors.Alert,
                                )
                            }
                        }

                        // Selected window outline
                        val selLeft = ((model.selectedStartMin - winStart) / winSpan).coerceIn(0f, 1f)
                        val selWidth = (model.durationMins.coerceAtLeast(15) / winSpan)
                            .coerceIn(0.02f, (1f - selLeft).coerceAtLeast(0.02f))
                        Box(
                            modifier = Modifier
                                .offset(x = barW * selLeft)
                                .width(barW * selWidth)
                                .fillMaxHeight()
                                .padding(vertical = 1.dp)
                                .clip(RoundedCornerShape(4.dp))
                                .background(SuperappColors.Ink.copy(alpha = 0.08f))
                                .border(2.dp, SuperappColors.Ink, RoundedCornerShape(4.dp)),
                        )
                    }
                }
            }
        }

        // Tapped busy-block details
        val busyDetail = inspectedBusy
        if (busyDetail != null) {
            val (who, blk) = busyDetail
            val locSuffix = if (blk.location.isEmpty()) "" else " · ${blk.location}"
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(6.dp))
                    .background(SuperappColors.InsetBg)
                    .border(1.dp, SuperappColors.Border, RoundedCornerShape(6.dp))
                    .padding(horizontal = 10.dp, vertical = 6.dp),
            ) {
                Text(
                    text = "$who: ${if (blk.isPrivate) "Busy (private)" else blk.title}$locSuffix (${blk.timeLabel})",
                    fontSize = 11.5.sp,
                    color = SuperappColors.Ink,
                )
            }
        }

        // Suggested 15-min open slots
        if (model.suggestions.isNotEmpty()) {
            Column(verticalArrangement = Arrangement.spacedBy(5.dp)) {
                Text(
                    text = "SUGGESTED OPEN SLOTS",
                    fontFamily = SuperappColors.Mono,
                    fontSize = 10.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = SuperappColors.InkMuted,
                )
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    for (slot in model.suggestions) {
                        val shape = RoundedCornerShape(6.dp)
                        val label = if (slot.allChecked) slot.label else "${slot.label} · partial"
                        Box(
                            modifier = Modifier
                                .clip(shape)
                                .background(if (slot.isSelected) SuperappColors.Ink else SuperappColors.Surface)
                                .border(
                                    1.dp,
                                    if (slot.isSelected) SuperappColors.Ink else SuperappColors.Border,
                                    shape,
                                )
                                .then(
                                    if (interactive) {
                                        Modifier.clickable {
                                            store.calendarTracksSelectSlot(panelId, slot.startMin)
                                        }
                                    } else {
                                        Modifier
                                    },
                                )
                                .padding(horizontal = 9.dp, vertical = 5.dp),
                        ) {
                            Text(
                                text = label,
                                fontFamily = SuperappColors.Mono,
                                fontSize = 11.sp,
                                color = if (slot.isSelected) SuperappColors.InkInverse else SuperappColors.Ink,
                            )
                        }
                    }
                }
            }
        }
    }
}

private fun shortZoneLabel(zone: String): String =
    zone.substringAfterLast('/').replace('_', ' ')

private fun formatHm(mins: Int): String {
    val clamped = mins.coerceIn(0, 24 * 60)
    return "%02d:%02d".format(clamped / 60, clamped % 60)
}
