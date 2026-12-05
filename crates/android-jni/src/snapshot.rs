//! Converts `ShellState` into a single-pass, deduplicated `AppSnapshot` DTO.
//!
//! Renders each live `PanelView` at most once per snapshot and peeks (rather than
//! destructively draining) pending effects so failed JSON serialization never drops effects.

use std::collections::{BTreeMap, HashMap};

use superapp_core::{
    AgentStreamTail, Align, AttachmentChip, AutocompleteItem, Brick, ComposerView,
    ContextPillRef, ConversationTurnView, ConversationView, DocBlock, DocMode, EditorPresentation,
    EditorSyntax, Effect, ExistingMatch, FeedEntry, FileViewerContent, FileViewerModel, FormField,
    FrozenContextPill, GlobalAlert, InlineSpan, InlineStat, InspectedContext, LauncherItem,
    ListViewModel, MediaKind, MetaEntry, NavEntry, NavTarget, OverlayMode, PanelAction,
    PanelContext, PanelId, PanelPickerOption, PanelView, PathBarMode, PathBarModel, ProjectedRow,
    RichDoc, SelectOption, ShellState, SidebarHierarchyTab, SidebarViewInfo, SqlQuery, TextKind,
    TextRunBlock, Tone, ToolCallCardView, ViewerFitMode, utf8_spans_to_utf16,
};

use crate::dto::{
    AgentStreamTailDto, AppSnapshot, ArchiveEntryRowDto, AttachmentChipDto, AutocompleteDto,
    AvailabilityTrackDto, BarChartColumnDto, BarSegmentDto, BrickDto, ComposerViewDto,
    ContextPillRefDto, ConversationTurnViewDto,
    ConversationViewDto, CustomBarItemDto, CustomNodeKindDto, CustomStyleDto, CustomTabItemDto,
    CustomUiNodeDto, DocBlockDto, EffectDto, ExistingMatchDto, FeedEntryDto, FileViewerContentDto,
    FileViewerModelDto, FooterSnapshotDto, FormFieldDto, FrozenContextPillDto, GlobalAlertDto,
    InlineSpanDto, InlineStatDto, LauncherItemDto, ListViewModelDto, LocusDto, MetaEntryDto,
    MonthDayCellDto, MonthEventChipDto, MonthGridModelDto, NavEntryDto, NavTargetDto,
    PanelActionDto, PanelContextDto, PanelPickerOptionDto, PanelViewDto, PathBarModeDto,
    PathBarModelDto, PathCompletionItemDto, PathCrumbDto, PdfPageDimDto, ProjectedRowDto,
    RichDocDto, SelectOptionDto, SidebarTabDto, SidebarViewInfoDto, SourceStyleSpanDto,
    SqlQueryDto, SuggestedTimeSlotDto, TextBlockDto, TimeGridAllDayItemDto, TimeGridBlockDto,
    TimeGridDayColDto, TimeGridModelDto, TimeTracksModelDto, ToolCallCardViewDto, ToolCallFieldDto,
    TrackBusyBlockDto,
};

fn tone_str(t: Tone) -> String {
    match t {
        Tone::Neutral => "neutral",
        Tone::Strong => "strong",
        Tone::Signal => "signal",
        Tone::Alert => "alert",
    }
    .into()
}

fn overlay_str(m: OverlayMode) -> String {
    match m {
        OverlayMode::None => "None",
        OverlayMode::Launcher => "Launcher",
        OverlayMode::History => "History",
        OverlayMode::ContextInspector => "ContextInspector",
        OverlayMode::Help => "Help",
    }
    .into()
}

fn convert_row(r: ProjectedRow) -> ProjectedRowDto {
    let (badge_label, badge_tone) = match r.badge {
        Some((lbl, t)) => (Some(lbl), Some(tone_str(t))),
        None => (None, None),
    };
    ProjectedRowDto {
        key: r.key,
        title: r.title,
        subtitle: r.subtitle,
        meta: r.meta,
        badge_label,
        badge_tone,
        unread: r.unread,
        starred: r.starred,
        checked: r.checked,
        cells: r.cells,
        cell_nulls: r.cell_nulls,
        has_target: r.target.is_some(),
        is_cursor: r.is_cursor,
        is_marked: r.is_marked,
        is_retained: r.is_retained,
        section_header: r.section_header,
    }
}

fn convert_listview(lv: ListViewModel) -> ListViewModelDto {
    ListViewModelDto {
        id: lv.id,
        placeholder: lv.placeholder,
        columns: lv.columns,
        column_weights: lv.column_weights,
        filter_text: lv.filter_text,
        filter_focused: lv.filter_focused,
        filter_errors: lv.filter_errors,
        autocomplete: lv
            .autocomplete
            .into_iter()
            .map(|a: AutocompleteItem| AutocompleteDto {
                display: a.display,
                detail: a.detail,
                insert_text: a.insert_text,
            })
            .collect(),
        autocomplete_selected: lv.autocomplete_selected,
        total_count: lv.total_count,
        matched_count: lv.matched_count,
        marked_count: lv.marked_count,
        rows: lv.rows.into_iter().map(convert_row).collect(),
        hidden_marked: lv.hidden_marked.into_iter().take(50).map(convert_row).collect(),
        available_tags: lv.available_tags,
    }
}

fn align_str(a: Align) -> String {
    match a {
        Align::Left => "left",
        Align::Center => "center",
        Align::Right => "right",
    }
    .into()
}

fn convert_attachment(a: AttachmentChip) -> AttachmentChipDto {
    AttachmentChipDto {
        id: a.id,
        filename: a.filename,
        mime_type: a.mime_type,
        size_bytes: a.size_bytes,
        downloaded: a.downloaded,
        local_path: a.local_path,
        removable: a.removable,
    }
}

fn convert_inline_span(s: InlineSpan) -> InlineSpanDto {
    match s {
        InlineSpan::Text {
            text,
            bold,
            italic,
            underline,
            strike,
            code,
            color,
            link,
        } => InlineSpanDto::Text {
            text,
            bold,
            italic,
            underline,
            strike,
            code,
            color,
            link,
        },
        InlineSpan::InlineImage {
            hash,
            source_url,
            local_path,
            alt,
            width,
            height,
            link,
            failed,
        } => InlineSpanDto::InlineImage {
            hash,
            source_url,
            local_path,
            alt,
            width,
            height,
            link,
            failed,
        },
        InlineSpan::Swatch { color } => InlineSpanDto::Swatch { color },
        InlineSpan::Badge { text, bg, color } => InlineSpanDto::Badge { text, bg, color },
        InlineSpan::LineBreak => InlineSpanDto::LineBreak,
    }
}

fn convert_doc_block(b: DocBlock) -> DocBlockDto {
    match b {
        DocBlock::Paragraph {
            align,
            truncate,
            spans,
        } => DocBlockDto::Paragraph {
            align: align_str(align),
            truncate,
            spans: spans.into_iter().map(convert_inline_span).collect(),
        },
        DocBlock::Heading {
            level,
            align,
            spans,
        } => DocBlockDto::Heading {
            level,
            align: align_str(align),
            spans: spans.into_iter().map(convert_inline_span).collect(),
        },
        DocBlock::Quote {
            toggle_id,
            collapsed_label,
            expanded,
            blocks,
        } => DocBlockDto::Quote {
            toggle_id,
            collapsed_label,
            expanded,
            blocks: blocks.into_iter().map(convert_doc_block).collect(),
        },
        DocBlock::List { ordered, items } => DocBlockDto::List {
            ordered,
            items: items
                .into_iter()
                .map(|i| i.into_iter().map(convert_doc_block).collect())
                .collect(),
        },
        DocBlock::CodeBlock { text } => DocBlockDto::CodeBlock { text },
        DocBlock::Rule => DocBlockDto::Rule,
        DocBlock::Image {
            hash,
            source_url,
            local_path,
            alt,
            width,
            height,
            link,
            align,
            is_avatar,
            failed,
        } => DocBlockDto::Image {
            hash,
            source_url,
            local_path,
            alt,
            width,
            height,
            link,
            align: align_str(align),
            is_avatar,
            failed,
        },
        DocBlock::Table {
            headers,
            rows,
            col_aligns,
        } => DocBlockDto::Table {
            headers: headers
                .into_iter()
                .map(|c| c.into_iter().map(convert_inline_span).collect())
                .collect(),
            rows: rows
                .into_iter()
                .map(|r| {
                    r.into_iter()
                        .map(|c| c.into_iter().map(convert_inline_span).collect())
                        .collect()
                })
                .collect(),
            col_aligns: col_aligns.into_iter().map(align_str).collect(),
        },
        DocBlock::Card {
            bg,
            fg,
            border,
            padding_px,
            radius_px,
            max_width_px,
            align,
            blocks,
        } => DocBlockDto::Card {
            bg,
            fg,
            border,
            padding_px,
            radius_px,
            max_width_px,
            align: align_str(align),
            blocks: blocks.into_iter().map(convert_doc_block).collect(),
        },
        DocBlock::Columns { cols } => DocBlockDto::Columns {
            cols: cols
                .into_iter()
                .map(|c| c.into_iter().map(convert_doc_block).collect())
                .collect(),
        },
        DocBlock::ButtonLink {
            label,
            href,
            bg,
            fg,
            align,
            full_width,
        } => DocBlockDto::ButtonLink {
            label,
            href,
            bg,
            fg,
            align: align_str(align),
            full_width,
        },
        DocBlock::Media {
            media_id,
            kind,
            src_url,
            mime_type,
            poster_hash,
            poster_url,
            poster_local_path,
            width,
            height,
            autoplay,
            muted,
            looping,
            fallback_label,
        } => DocBlockDto::Media {
            media_id,
            kind: match kind {
                superapp_core::MediaKind::Video => "video".into(),
                superapp_core::MediaKind::Audio => "audio".into(),
            },
            src_url,
            mime_type,
            poster_hash,
            poster_url,
            poster_local_path,
            width,
            height,
            autoplay,
            muted,
            looping,
            fallback_label,
        },
        DocBlock::BarChart {
            bars,
            max_height_px,
        } => DocBlockDto::BarChart {
            bars: bars
                .into_iter()
                .map(|col| BarChartColumnDto {
                    label: col.label,
                    segments: col
                        .segments
                        .into_iter()
                        .map(|s| BarSegmentDto {
                            value: s.value,
                            color: s.color,
                        })
                        .collect(),
                })
                .collect(),
            max_height_px,
        },
        DocBlock::SegmentedBar {
            segments,
            height_px,
        } => DocBlockDto::SegmentedBar {
            segments: segments
                .into_iter()
                .map(|s| BarSegmentDto {
                    value: s.value,
                    color: s.color,
                })
                .collect(),
            height_px,
        },
    }
}

fn convert_rich_doc(d: RichDoc) -> RichDocDto {
    RichDocDto {
        mode: match d.mode {
            DocMode::Reader => "reader".into(),
            DocMode::Original => "original".into(),
        },
        fallback_note: d.fallback_note,
        blocks: d.blocks.into_iter().map(convert_doc_block).collect(),
    }
}

fn convert_form_field(f: FormField) -> FormFieldDto {
    match f {
        FormField::Select {
            id,
            label,
            selected_value,
            options,
        } => FormFieldDto::Select {
            id,
            label,
            selected_value,
            options: options
                .into_iter()
                .map(|o: SelectOption| SelectOptionDto {
                    value: o.value,
                    label: o.label,
                    detail: o.detail,
                })
                .collect(),
        },
        FormField::TextLine {
            id,
            label,
            value,
            placeholder,
            secret,
            read_only,
            suggestions,
        } => FormFieldDto::TextLine {
            id,
            label,
            value,
            placeholder,
            secret,
            read_only,
            suggestions,
        },
        FormField::AttachmentList {
            id,
            label,
            items,
            can_add,
        } => FormFieldDto::AttachmentList {
            id,
            label,
            items: items.into_iter().map(convert_attachment).collect(),
            can_add,
        },
        FormField::Toggle {
            id,
            label,
            checked,
            detail,
            read_only,
        } => FormFieldDto::Toggle {
            id,
            label,
            checked,
            detail,
            read_only,
        },
    }
}

fn convert_brick(b: Brick) -> BrickDto {
    match b {
        Brick::Header {
            eyebrow,
            title,
            stats,
        } => BrickDto::Header {
            eyebrow,
            title,
            stats: stats
                .into_iter()
                .map(|s: InlineStat| InlineStatDto {
                    label: s.label,
                    value: s.value,
                    tone: tone_str(s.tone),
                })
                .collect(),
        },
        Brick::ListView(lv) => BrickDto::ListView {
            model: convert_listview(lv),
        },
        Brick::Meta(entries) => BrickDto::Meta {
            entries: entries
                .into_iter()
                .map(|e: MetaEntry| MetaEntryDto {
                    key: e.key,
                    value: e.value,
                    link: e.link.map(|t: NavTarget| NavTargetDto {
                        kind: t.kind,
                        arg: t.arg,
                        label: t.label,
                    }),
                })
                .collect(),
        },
        Brick::Text(blocks) => BrickDto::Text {
            blocks: blocks
                .into_iter()
                .map(|blk: TextRunBlock| match blk.kind {
                    TextKind::Body => TextBlockDto {
                        kind: "body".into(),
                        language: None,
                        caption: None,
                        tone: None,
                        content: blk.content,
                    },
                    TextKind::Subheading => TextBlockDto {
                        kind: "subheading".into(),
                        language: None,
                        caption: None,
                        tone: None,
                        content: blk.content,
                    },
                    TextKind::Quote => TextBlockDto {
                        kind: "quote".into(),
                        language: None,
                        caption: None,
                        tone: None,
                        content: blk.content,
                    },
                    TextKind::Code { language, caption } => TextBlockDto {
                        kind: "code".into(),
                        language: Some(language),
                        caption,
                        tone: None,
                        content: blk.content,
                    },
                    TextKind::Callout(tone) => TextBlockDto {
                        kind: "callout".into(),
                        language: None,
                        caption: None,
                        tone: Some(tone_str(tone)),
                        content: blk.content,
                    },
                })
                .collect(),
        },
        Brick::Feed(entries) => BrickDto::Feed {
            entries: entries
                .into_iter()
                .map(|e: FeedEntry| FeedEntryDto {
                    id: e.id,
                    author: e.author,
                    role: e.role,
                    timestamp: e.timestamp,
                    body: e.body,
                    emphasized: e.emphasized,
                    rich_body: e.rich_body.map(convert_rich_doc),
                    collapsed: e.collapsed,
                    preview_snippet: e.preview_snippet,
                    recipients_summary: e.recipients_summary,
                    attachments: e.attachments.into_iter().map(convert_attachment).collect(),
                    is_draft: e.is_draft,
                    draft_status: e.draft_status,
                    draft_target: e.draft_target.map(|t: NavTarget| NavTargetDto {
                        kind: t.kind,
                        arg: t.arg,
                        label: t.label,
                    }),
                })
                .collect(),
        },
        Brick::Editor {
            label,
            content,
            placeholder,
            status,
            can_undo,
            can_redo,
            presentation,
            syntax,
            style_spans,
            read_only,
            error,
            restored_selection,
            restored_selection_epoch,
        } => {
            let utf16_spans = utf8_spans_to_utf16(&content, &style_spans)
                .into_iter()
                .map(|s| SourceStyleSpanDto {
                    start: s.start,
                    end: s.end,
                    bold: s.style.bold,
                    italic: s.style.italic,
                    dim: s.style.dim,
                })
                .collect();
            let (restored_selection_start, restored_selection_end) = match restored_selection {
                Some((a, h)) => (
                    Some(superapp_core::utf8_offset_to_utf16(&content, a)),
                    Some(superapp_core::utf8_offset_to_utf16(&content, h)),
                ),
                None => (None, None),
            };
            BrickDto::Editor {
                label,
                content,
                placeholder,
                status,
                can_undo,
                can_redo,
                presentation: match presentation {
                    EditorPresentation::Card => "card".into(),
                    EditorPresentation::Document => "document".into(),
                },
                syntax: match syntax {
                    EditorSyntax::Plain => "plain".into(),
                    EditorSyntax::MarkdownSource => "markdown".into(),
                },
                style_spans: utf16_spans,
                read_only,
                error,
                restored_selection_start,
                restored_selection_end,
                restored_selection_epoch,
            }
        }
        Brick::RichDocument(doc) => BrickDto::RichDocument {
            doc: convert_rich_doc(doc),
        },
        Brick::Form(fields) => BrickDto::Form {
            fields: fields.into_iter().map(convert_form_field).collect(),
        },
        Brick::Conversation(conv) => BrickDto::Conversation {
            conversation: convert_conversation(conv),
        },
        Brick::Composer(comp) => BrickDto::Composer {
            composer: convert_composer(comp),
        },
        Brick::Custom(node) => BrickDto::Custom {
            node: convert_custom_node(node),
        },
        Brick::Terminal(term) => BrickDto::Terminal {
            title: term.title,
            status: term.status,
            desktop_supported: term.desktop_supported,
        },
        Brick::TimeGrid(m) => BrickDto::TimeGrid {
            model: TimeGridModelDto {
                days: m
                    .days
                    .into_iter()
                    .map(|d| TimeGridDayColDto {
                        date: d.date,
                        weekday_short: d.weekday_short,
                        day_num: d.day_num,
                        is_today: d.is_today,
                        is_weekend: d.is_weekend,
                        is_selected: d.is_selected,
                    })
                    .collect(),
                all_day_items: m
                    .all_day_items
                    .into_iter()
                    .map(|i| TimeGridAllDayItemDto {
                        event_id: i.event_id,
                        title: i.title,
                        calendar_label: i.calendar_label,
                        start_col: i.start_col,
                        span_cols: i.span_cols,
                        row_slot: i.row_slot,
                        is_selected: i.is_selected,
                        needs_reply: i.needs_reply,
                        declined: i.declined,
                        read_only: i.read_only,
                    })
                    .collect(),
                all_day_overflow: m.all_day_overflow,
                all_day_expanded: m.all_day_expanded,
                blocks: m
                    .blocks
                    .into_iter()
                    .map(|b| TimeGridBlockDto {
                        event_id: b.event_id,
                        title: b.title,
                        time_label: b.time_label,
                        calendar_label: b.calendar_label,
                        video_provider: b.video_provider,
                        col: b.col,
                        start_min: b.start_min,
                        end_min: b.end_min,
                        lane: b.lane,
                        lane_count: b.lane_count,
                        is_selected: b.is_selected,
                        is_primary_cal: b.is_primary_cal,
                        is_transparent: b.is_transparent,
                        needs_reply: b.needs_reply,
                        declined: b.declined,
                        read_only: b.read_only,
                        can_drag: b.can_drag,
                        is_recurring: b.is_recurring,
                        is_draft: b.is_draft,
                    })
                    .collect(),
                now_col: m.now_col,
                now_min: m.now_min,
                display_zone: m.display_zone,
                filter_text: m.filter_text,
                filter_focused: m.filter_focused,
                filter_errors: m.filter_errors,
                day_count_label: m.day_count_label,
                status_line: m.status_line,
                loading: m.loading,
            },
        },
        Brick::MonthGrid(m) => BrickDto::MonthGrid {
            model: MonthGridModelDto {
                year: m.year,
                month: m.month,
                month_label: m.month_label,
                cells: m
                    .cells
                    .into_iter()
                    .map(|c| MonthDayCellDto {
                        date: c.date,
                        day_num: c.day_num,
                        in_month: c.in_month,
                        is_today: c.is_today,
                        is_weekend: c.is_weekend,
                        is_selected: c.is_selected,
                        events: c
                            .events
                            .into_iter()
                            .map(|e| MonthEventChipDto {
                                event_id: e.event_id,
                                title: e.title,
                                time_prefix: e.time_prefix,
                                is_selected: e.is_selected,
                                is_primary_cal: e.is_primary_cal,
                                needs_reply: e.needs_reply,
                                declined: e.declined,
                            })
                            .collect(),
                        overflow_count: c.overflow_count,
                    })
                    .collect(),
                filter_text: m.filter_text,
                filter_focused: m.filter_focused,
                filter_errors: m.filter_errors,
                status_line: m.status_line,
                loading: m.loading,
            },
        },
        Brick::TimeTracks(m) => BrickDto::TimeTracks {
            model: TimeTracksModelDto {
                date: m.date,
                window_start_min: m.window_start_min,
                window_end_min: m.window_end_min,
                selected_start_min: m.selected_start_min,
                duration_mins: m.duration_mins,
                display_zone: m.display_zone,
                coverage_summary: m.coverage_summary,
                overlap_warnings: m.overlap_warnings,
                stale: m.stale,
                loading: m.loading,
                tracks: m
                    .tracks
                    .into_iter()
                    .map(|t| AvailabilityTrackDto {
                        id: t.id,
                        label: t.label,
                        detail: t.detail,
                        coverage: match t.coverage {
                            superapp_core::TrackCoverage::Checked => "checked",
                            superapp_core::TrackCoverage::Unknown => "unknown",
                            superapp_core::TrackCoverage::Error => "error",
                        }
                        .into(),
                        optional: t.optional,
                        busy: t
                            .busy
                            .into_iter()
                            .map(|b| TrackBusyBlockDto {
                                start_min: b.start_min,
                                end_min: b.end_min,
                                title: b.title,
                                time_label: b.time_label,
                                location: b.location,
                                calendar_label: b.calendar_label,
                                is_private: b.is_private,
                            })
                            .collect(),
                    })
                    .collect(),
                suggestions: m
                    .suggestions
                    .into_iter()
                    .map(|s| SuggestedTimeSlotDto {
                        start_min: s.start_min,
                        end_min: s.end_min,
                        label: s.label,
                        all_checked: s.all_checked,
                        is_selected: s.is_selected,
                    })
                    .collect(),
            },
        },
        Brick::PathBar(model) => BrickDto::PathBar {
            model: convert_path_bar(model),
        },
        Brick::FileViewer(model) => BrickDto::FileViewer {
            model: convert_file_viewer(model),
        },
        Brick::PanelApprovals(cards) => BrickDto::PanelApprovals {
            cards: cards
                .into_iter()
                .map(|c| crate::dto::PanelApprovalCardDto {
                    chat_id: c.chat_id,
                    run_id: c.run_id,
                    call_id: c.call_id,
                    action_name: c.action_name,
                    summary_label: c.summary_label,
                    origin_label: c.origin_label,
                    prompt_preview: c.prompt_preview,
                    input_fields: c
                        .input_fields
                        .into_iter()
                        .map(|(key, value)| ToolCallFieldDto { key, value })
                        .collect(),
                    input_json: c.input_json,
                    allow_enabled: c.allow_enabled,
                })
                .collect(),
        },
    }
}

fn fit_mode_parts(mode: ViewerFitMode) -> (String, u16) {
    match mode {
        ViewerFitMode::FitPage => ("fitPage".into(), 100),
        ViewerFitMode::FitWidth => ("fitWidth".into(), 100),
        ViewerFitMode::ZoomPercent(pct) => ("zoom".into(), pct),
    }
}

fn convert_path_bar(m: PathBarModel) -> PathBarModelDto {
    let mode = match m.mode {
        PathBarMode::Breadcrumbs => PathBarModeDto::Breadcrumbs,
        PathBarMode::GoTo {
            input,
            completions,
            selected,
        } => PathBarModeDto::GoTo {
            input,
            completions: completions
                .into_iter()
                .map(|c| PathCompletionItemDto {
                    label: c.label,
                    detail: c.detail,
                    value: c.value,
                    is_dir: c.is_dir,
                })
                .collect(),
            selected,
        },
        PathBarMode::NewDir { input } => PathBarModeDto::NewDir { input },
        PathBarMode::Rename {
            input,
            select_all_once,
        } => PathBarModeDto::Rename {
            input,
            select_all_once,
        },
        PathBarMode::ConfirmDelete { paths, summary } => {
            PathBarModeDto::ConfirmDelete { paths, summary }
        }
    };
    PathBarModelDto {
        panel_id: m.panel_id,
        crumbs: m
            .crumbs
            .into_iter()
            .map(|c| PathCrumbDto {
                label: c.label,
                path: c.path,
            })
            .collect(),
        sort_label: m.sort_label,
        hidden_shown: m.hidden_shown,
        mode,
        status_message: m.status_message,
        status_is_error: m.status_is_error,
        permission_required: m.permission_required,
    }
}

fn convert_file_viewer(m: FileViewerModel) -> FileViewerModelDto {
    let content = match m.content {
        FileViewerContent::Loading { label } => FileViewerContentDto::Loading { label },
        FileViewerContent::Error { message } => FileViewerContentDto::Error { message },
        FileViewerContent::Empty { message } => FileViewerContentDto::Empty { message },
        FileViewerContent::Text {
            content,
            monospace,
            truncated_at,
            total_bytes,
        } => FileViewerContentDto::Text {
            content,
            monospace,
            truncated_at,
            total_bytes,
        },
        FileViewerContent::Image {
            local_path,
            pixel_width,
            pixel_height,
            fit_mode,
        } => {
            let (fit_str, zoom_pct) = fit_mode_parts(fit_mode);
            FileViewerContentDto::Image {
                local_path,
                pixel_width,
                pixel_height,
                fit_mode: fit_str,
                zoom_percent: zoom_pct,
            }
        }
        FileViewerContent::Pdf {
            doc_id,
            local_path,
            page_count,
            pages,
            fit_mode,
            current_page,
            scroll_request_seq,
            copy_progress,
        } => {
            let (fit_str, zoom_pct) = fit_mode_parts(fit_mode);
            FileViewerContentDto::Pdf {
                doc_id,
                local_path,
                page_count,
                pages: pages
                    .into_iter()
                    .map(|p| PdfPageDimDto {
                        width_pt: p.width_pt,
                        height_pt: p.height_pt,
                    })
                    .collect(),
                fit_mode: fit_str,
                zoom_percent: zoom_pct,
                current_page,
                scroll_request_seq,
                copy_progress,
            }
        }
        FileViewerContent::Media {
            media_id,
            local_path,
            kind,
            aspect_ratio,
            playing,
            position_ms,
            duration_ms,
            error,
        } => FileViewerContentDto::Media {
            media_id,
            local_path,
            is_video: kind == MediaKind::Video,
            aspect_w: aspect_ratio.map(|(w, _)| w),
            aspect_h: aspect_ratio.map(|(_, h)| h),
            playing,
            position_ms,
            duration_ms,
            error,
        },
        FileViewerContent::Archive {
            format_label,
            total_entries,
            truncated,
            entries,
        } => FileViewerContentDto::Archive {
            format_label,
            total_entries,
            truncated,
            entries: entries
                .into_iter()
                .map(|e| ArchiveEntryRowDto {
                    path: e.path,
                    is_dir: e.is_dir,
                    size_bytes: e.size_bytes,
                })
                .collect(),
        },
    };
    FileViewerModelDto {
        panel_id: m.panel_id,
        source_path: m.source_path,
        is_attachment: m.is_attachment,
        content,
    }
}

fn convert_custom_style(s: superapp_core::CustomStyle) -> CustomStyleDto {
    use superapp_core::{
        CustomAlign, CustomFontSize, CustomFontWeight, CustomInk, CustomJustify, CustomSurface,
    };
    CustomStyleDto {
        surface: match s.surface {
            CustomSurface::Transparent => "transparent",
            CustomSurface::Surface => "surface",
            CustomSurface::Inset => "inset",
            CustomSurface::Cursor => "cursor",
        }
        .into(),
        ink: match s.ink {
            CustomInk::Default => "default",
            CustomInk::Secondary => "secondary",
            CustomInk::Muted => "muted",
            CustomInk::Inverse => "inverse",
        }
        .into(),
        tone: tone_str(s.tone),
        font_size: match s.font_size {
            CustomFontSize::Xs => "xs",
            CustomFontSize::Sm => "sm",
            CustomFontSize::Md => "md",
            CustomFontSize::Lg => "lg",
            CustomFontSize::Xl => "xl",
            CustomFontSize::Display => "display",
        }
        .into(),
        font_weight: match s.font_weight {
            CustomFontWeight::Light => "light",
            CustomFontWeight::Regular => "regular",
            CustomFontWeight::Medium => "medium",
            CustomFontWeight::Semibold => "semibold",
        }
        .into(),
        mono: s.mono,
        truncate: s.truncate,
        gap_px: s.gap_px,
        pad_x_px: s.pad_x_px,
        pad_y_px: s.pad_y_px,
        border: s.border,
        radius_px: s.radius_px,
        flex_weight: s.flex_weight,
        fill_width: s.fill_width,
        align: match s.align {
            CustomAlign::Start => "start",
            CustomAlign::Center => "center",
            CustomAlign::End => "end",
            CustomAlign::Stretch => "stretch",
        }
        .into(),
        justify: match s.justify {
            CustomJustify::Start => "start",
            CustomJustify::Center => "center",
            CustomJustify::End => "end",
            CustomJustify::SpaceBetween => "spaceBetween",
        }
        .into(),
    }
}

fn convert_custom_node(node: superapp_core::CustomUiNode) -> CustomUiNodeDto {
    use superapp_core::CustomNodeKind;
    let kind = match node.kind {
        CustomNodeKind::Column => CustomNodeKindDto::Column,
        CustomNodeKind::Row => CustomNodeKindDto::Row,
        CustomNodeKind::Wrap => CustomNodeKindDto::Wrap,
        CustomNodeKind::Card { on_click } => CustomNodeKindDto::Card { on_click },
        CustomNodeKind::Scroll { max_height_px } => CustomNodeKindDto::Scroll { max_height_px },
        CustomNodeKind::Divider => CustomNodeKindDto::Divider,
        CustomNodeKind::Spacer { size_px } => CustomNodeKindDto::Spacer { size_px },
        CustomNodeKind::Text { text, selectable } => CustomNodeKindDto::Text { text, selectable },
        CustomNodeKind::Metric {
            label,
            value,
            detail,
            tone,
        } => CustomNodeKindDto::Metric {
            label,
            value,
            detail,
            tone: tone_str(tone),
        },
        CustomNodeKind::Badge { label, tone } => CustomNodeKindDto::Badge {
            label,
            tone: tone_str(tone),
        },
        CustomNodeKind::Progress {
            value_permille,
            label,
            tone,
        } => CustomNodeKindDto::Progress {
            value_permille,
            label,
            tone: tone_str(tone),
        },
        CustomNodeKind::BarChart { items, max_value } => CustomNodeKindDto::BarChart {
            items: items
                .into_iter()
                .map(|i| CustomBarItemDto {
                    label: i.label,
                    value: i.value,
                    detail: i.detail,
                    tone: tone_str(i.tone),
                })
                .collect(),
            max_value,
        },
        CustomNodeKind::Sparkline {
            values,
            label,
            tone,
        } => CustomNodeKindDto::Sparkline {
            values,
            label,
            tone: tone_str(tone),
        },
        CustomNodeKind::Spinner { label } => CustomNodeKindDto::Spinner { label },
        CustomNodeKind::Button {
            label,
            tone,
            disabled,
            on_click,
        } => CustomNodeKindDto::Button {
            label,
            tone: tone_str(tone),
            disabled,
            on_click,
        },
        CustomNodeKind::Toggle {
            label,
            checked,
            disabled,
            on_change,
        } => CustomNodeKindDto::Toggle {
            label,
            checked,
            disabled,
            on_change,
        },
        CustomNodeKind::Tabs {
            items,
            active_id,
            on_select,
        } => CustomNodeKindDto::Tabs {
            items: items
                .into_iter()
                .map(|t| CustomTabItemDto {
                    id: t.id,
                    label: t.label,
                })
                .collect(),
            active_id,
            on_select,
        },
        CustomNodeKind::Input {
            input_id,
            value,
            placeholder,
            multiline,
            on_change,
            on_submit,
        } => CustomNodeKindDto::Input {
            input_id,
            value,
            placeholder,
            multiline,
            on_change,
            on_submit,
        },
    };
    CustomUiNodeDto {
        id: node.id,
        kind,
        style: convert_custom_style(node.style),
        children: node.children.into_iter().map(convert_custom_node).collect(),
    }
}

fn convert_frozen_pill(p: FrozenContextPill) -> FrozenContextPillDto {
    FrozenContextPillDto {
        kind: p.key.kind,
        arg: p.key.arg,
        title: p.title,
        about: p.about,
        rendered_markdown: p.rendered_markdown,
        sql_queries: p
            .sql_queries
            .into_iter()
            .map(|q| SqlQueryDto {
                name: q.name,
                sql: q.sql,
                rows_returned: q.rows_returned,
            })
            .collect(),
    }
}

fn convert_tool_call(c: ToolCallCardView) -> ToolCallCardViewDto {
    ToolCallCardViewDto {
        call_id: c.call_id,
        run_id: c.run_id,
        action_name: c.action_name,
        summary_label: c.summary_label,
        input_fields: c
            .input_fields
            .into_iter()
            .map(|(key, value)| ToolCallFieldDto { key, value })
            .collect(),
        input_json: c.input_json,
        output_preview: c.output_preview,
        status: c.status.as_str().into(),
        writes: c.writes,
        expanded: c.expanded,
        allow_enabled: c.allow_enabled,
        remote_decision_note: c.remote_decision_note,
    }
}

fn convert_conversation(c: ConversationView) -> ConversationViewDto {
    ConversationViewDto {
        chat_id: c.chat_id,
        turns: c
            .turns
            .into_iter()
            .map(|t: ConversationTurnView| ConversationTurnViewDto {
                id: t.id,
                is_user: t.is_user,
                text: t.text,
                rich_body: t.rich_body.map(convert_rich_doc),
                contexts: t.contexts.into_iter().map(convert_frozen_pill).collect(),
                thinking: t.thinking,
                thinking_expanded: t.thinking_expanded,
                server_searches: t.server_searches,
                calls: t.calls.into_iter().map(convert_tool_call).collect(),
                usage_label: t.usage_label,
                stop_reason_label: t.stop_reason_label,
                created_label: t.created_label,
            })
            .collect(),
        stream_tail: c.stream_tail.map(|st: AgentStreamTail| AgentStreamTailDto {
            run_id: st.run_id,
            thinking: st.thinking,
            text: st.text,
            server_searches: st.server_searches,
        }),
        stream_rich_body: c.stream_rich_body.map(convert_rich_doc),
        error_banner: c.error_banner,
        api_key_missing: c.api_key_missing,
        empty_hint: c.empty_hint,
        active_run_is_remote: c.active_run_is_remote,
        active_origin_device_name: c.active_origin_device_name,
        sync_excluded: c.sync_excluded,
    }
}

fn convert_composer(c: ComposerView) -> ComposerViewDto {
    ComposerViewDto {
        text: c.text,
        placeholder: c.placeholder,
        pills: c
            .pills
            .into_iter()
            .map(|p: ContextPillRef| ContextPillRefDto {
                kind: p.key.kind,
                arg: p.key.arg,
                title: p.title,
                kind_label: p.kind_label,
            })
            .collect(),
        model_id: c.model_id,
        model_label: c.model_label,
        model_options: c
            .model_options
            .into_iter()
            .map(|o: SelectOption| SelectOptionDto {
                value: o.value,
                label: o.label,
                detail: o.detail,
            })
            .collect(),
        model_locked: c.model_locked,
        picker_open: c.picker_open,
        picker_query: c.picker_query,
        picker_selected: c.picker_selected,
        picker_options: c
            .picker_options
            .into_iter()
            .map(|o: PanelPickerOption| PanelPickerOptionDto {
                panel_id: o.panel_id,
                kind: o.key.kind,
                arg: o.key.arg,
                title: o.title,
                kind_label: o.kind_label,
                location_label: o.location_label,
                already_attached: o.already_attached,
            })
            .collect(),
        busy: c.busy,
    }
}

fn convert_action(a: &PanelAction) -> PanelActionDto {
    PanelActionDto {
        id: a.id.clone(),
        label: a.label.clone(),
        tone: tone_str(a.tone),
        enabled: a.enabled,
    }
}

fn convert_panel(v: PanelView) -> PanelViewDto {
    PanelViewDto {
        id: v.id.0,
        kind: v.key.kind,
        arg: v.key.arg,
        kind_label: v.kind_label,
        eyebrow: v.eyebrow,
        title: v.title,
        about: v.about,
        width_units: v.max_width.units(),
        supports_local_undo: v.supports_local_undo,
        is_editable: v.is_editable,
        custom_panel_generation: v.custom_panel_generation,
        bricks: v.document.bricks.into_iter().map(convert_brick).collect(),
    }
}

fn convert_sidebar_info(
    state: &ShellState,
    locus_idx: usize,
    s: SidebarViewInfo,
) -> SidebarViewInfoDto {
    let (left_parent_id, left_parent_title) = match s.left_parent {
        Some((pid, t)) => (Some(pid.0), Some(t)),
        None => (None, None),
    };
    let (right_child_id, right_child_title) = match s.right_child {
        Some((pid, t)) => (Some(pid.0), Some(t)),
        None => (None, None),
    };
    let sidebar_hierarchies = state
        .loci
        .get(locus_idx)
        .map(|l| l.sidebar.as_slice())
        .unwrap_or(&[]);
    SidebarViewInfoDto {
        active_panel: s.active_panel.0,
        active_hierarchy_id: s.active_hierarchy_id.0,
        is_focused: s.is_focused,
        left_parent_id,
        left_parent_title,
        right_child_id,
        right_child_title,
        depth_index: s.depth_index,
        depth_len: s.depth_len,
        tabs: s
            .tabs
            .into_iter()
            .map(|t: SidebarHierarchyTab| {
                let sh = sidebar_hierarchies.get(t.index);
                let active_pid = sh.and_then(|h| h.focused_panel());
                let lp_title = sh
                    .zip(active_pid)
                    .and_then(|(h, pid)| h.parent_of(pid))
                    .map(|pid| state.panel_title(pid));
                let rc_title = sh
                    .zip(active_pid)
                    .and_then(|(h, pid)| h.child_of(pid))
                    .map(|(cid, _)| state.panel_title(cid));
                SidebarTabDto {
                    id: t.id.0,
                    index: t.index,
                    label: t.label,
                    depth: t.depth,
                    is_active: t.is_active,
                    active_panel_id: active_pid.map(|p| p.0).unwrap_or(s.active_panel.0),
                    depth_index: sh.map(|h| h.focused_index).unwrap_or(0),
                    left_parent_title: lp_title,
                    right_child_title: rc_title,
                }
            })
            .collect(),
    }
}

fn convert_launcher_item(item: LauncherItem) -> LauncherItemDto {
    LauncherItemDto {
        kind: item.template.key.kind,
        arg: item.template.key.arg,
        title: item.template.title,
        kind_label: item.template.kind_label,
        subtitle: item.template.subtitle,
        existing: item.existing.map(|e: ExistingMatch| ExistingMatchDto {
            panel_id: e.panel_id.0,
            locus_id: e.locus_id.0,
            locus_index: e.locus_index,
            in_sidebar: e.in_sidebar,
            descendant_count: e.descendant_count,
        }),
    }
}

fn convert_context(c: PanelContext) -> PanelContextDto {
    let markdown = c.to_markdown();
    PanelContextDto {
        panel_id: c.panel_id.0,
        source_label: "PANEL CONTEXT".into(),
        is_frozen: false,
        can_jump_to_panel: false,
        identity: c.key.display(),
        kind_label: c.kind_label,
        title: c.title,
        about: c.about,
        width_units: c.width_units,
        parent_title: c.parent.map(|p| p.title),
        child_title: c.child.as_ref().map(|ch| ch.title.clone()),
        child_is_preview: c.child.is_some_and(|ch| ch.is_preview),
        sql_queries: c
            .sql_queries
            .into_iter()
            .map(|q: SqlQuery| SqlQueryDto {
                name: q.name,
                sql: q.sql,
                rows_returned: q.rows_returned,
            })
            .collect(),
        markdown,
    }
}

fn convert_inspected_context(c: InspectedContext) -> PanelContextDto {
    PanelContextDto {
        panel_id: 0,
        source_label: c.source_label,
        is_frozen: c.is_frozen,
        can_jump_to_panel: c.can_jump_to_panel,
        identity: c.key.display(),
        kind_label: c.kind_label,
        title: c.title,
        about: c.about,
        width_units: 6,
        parent_title: None,
        child_title: None,
        child_is_preview: false,
        sql_queries: c
            .sql_queries
            .into_iter()
            .map(|q: SqlQuery| SqlQueryDto {
                name: q.name,
                sql: q.sql,
                rows_returned: q.rows_returned,
            })
            .collect(),
        markdown: c.rendered_markdown,
    }
}

fn convert_effect(e: &Effect) -> EffectDto {
    match e {
        Effect::CopyToClipboard { label, text } => EffectDto {
            kind: "copyToClipboard".into(),
            label: label.clone(),
            text: Some(text.clone()),
            extra: None,
        },
        Effect::OpenUrl { url } => EffectDto {
            kind: "openUrl".into(),
            label: "Open URL".into(),
            text: Some(url.clone()),
            extra: None,
        },
        Effect::PickAttachment { panel_id, draft_id } => EffectDto {
            kind: "pickAttachment".into(),
            label: panel_id.to_string(),
            text: Some(draft_id.clone()),
            extra: None,
        },
        Effect::FilesOpenOs {
            path,
            is_attachment,
        } => EffectDto {
            kind: "filesOpenOs".into(),
            label: if *is_attachment {
                "attachment".into()
            } else {
                "file".into()
            },
            text: Some(path.clone()),
            extra: None,
        },
        Effect::FilesRequestStoragePermission => EffectDto {
            kind: "filesRequestStoragePermission".into(),
            label: "Grant All files access".into(),
            text: None,
            extra: None,
        },
        Effect::FilesMediaControl {
            panel_id,
            media_id,
            local_path,
            playing,
            seek_ms,
            release,
        } => EffectDto {
            kind: "filesMediaControl".into(),
            label: panel_id.to_string(),
            text: Some(local_path.clone()),
            extra: Some(
                serde_json::json!({
                    "panelId": panel_id,
                    "mediaId": media_id,
                    "localPath": local_path,
                    "playing": playing,
                    "seekMs": seek_ms,
                    "release": release,
                })
                .to_string(),
            ),
        },
        Effect::FilesClosePdfDoc { doc_id } => EffectDto {
            kind: "filesClosePdfDoc".into(),
            label: doc_id.to_string(),
            text: None,
            extra: None,
        },
        other => EffectDto {
            kind: other.kind_code().into(),
            label: other.summary(),
            text: None,
            extra: None,
        },
    }
}

/// Builds an immutable `AppSnapshot` while rendering each referenced `PanelView` at most once.
/// Peeks pending effects without clearing them; callers clear them only after serialization succeeds.
pub fn build_snapshot(state: &ShellState, revision: u64, last_error: Option<String>) -> AppSnapshot {
    build_snapshot_with_timer(state, revision, 0, None, last_error)
}

pub fn build_snapshot_with_timer(
    state: &ShellState,
    revision: u64,
    mail_wake_seq: u64,
    next_timer_delay_ms: Option<u64>,
    last_error: Option<String>,
) -> AppSnapshot {
    let pending_effects: Vec<EffectDto> = state
        .effects
        .peek_pending()
        .iter()
        .map(convert_effect)
        .collect();

    let focused_pid = state.focused_panel_id();
    let preview_pid = state.preview_panel_id();
    let fullscreen_pid = state.active_fullscreen_panel();

    let mut focused_actions: Vec<PanelActionDto> = Vec::new();
    let mut preview_actions: Vec<PanelActionDto> = Vec::new();
    let mut panels: BTreeMap<String, PanelViewDto> = BTreeMap::new();
    let mut rendered_ids: HashMap<PanelId, ()> = HashMap::new();
    let mut loci: Vec<LocusDto> = Vec::with_capacity(state.loci.len());

    let mut ensure_panel = |pid: PanelId| {
        if rendered_ids.contains_key(&pid) {
            return;
        }
        if let Some(view) = state.panel_view(pid) {
            if Some(pid) == focused_pid {
                focused_actions = view.actions.iter().map(convert_action).collect();
            }
            if Some(pid) == preview_pid {
                preview_actions = view.actions.iter().map(convert_action).collect();
            }
            rendered_ids.insert(pid, ());
            panels.insert(pid.0.to_string(), convert_panel(view));
        }
    };

    for (idx, locus) in state.loci.iter().enumerate() {
        let main_panel_ids: Vec<u64> = locus.main.panels.iter().map(|p| p.0).collect();
        for &pid in &locus.main.panels {
            ensure_panel(pid);
        }

        // Always expose each Locus's active Sidebar panel (force_open = true) so slide-in
        // transitions and Overview miniatures never flash blank. For the active Locus, expose
        // every Sidebar hierarchy's active panel so right-rail VerticalPager scrolls at 120Hz.
        let sb_info = state
            .sidebar_view_info_for_locus(idx, true)
            .map(|info| {
                ensure_panel(info.active_panel);
                if idx == state.active_locus {
                    for sh in &locus.sidebar {
                        if let Some(pid) = sh.focused_panel() {
                            ensure_panel(pid);
                        }
                    }
                }
                convert_sidebar_info(state, idx, info)
            });

        loci.push(LocusDto {
            id: locus.id.0,
            index: idx,
            main_title: state.locus_main_title(idx),
            main_panel_ids,
            main_focused_index: locus.main.focused_index,
            main_preview_index: locus.main.preview_index(),
            sidebar_open: locus.sidebar_open,
            sidebar_count: locus.sidebar.len(),
            focus_in_sidebar: locus.is_focus_in_sidebar(),
            sidebar_info: sb_info,
            camera_x_dp: None,
        });
    }

    if let Some(pid) = focused_pid {
        ensure_panel(pid);
    }
    if let Some(pid) = preview_pid {
        ensure_panel(pid);
    }
    if let Some(pid) = fullscreen_pid {
        ensure_panel(pid);
    }

    let footer = FooterSnapshotDto {
        focused_actions,
        has_preview: preview_pid.is_some(),
        preview_actions,
        global_alerts: state
            .global_alerts
            .iter()
            .map(|a: &GlobalAlert| GlobalAlertDto {
                id: a.id,
                message: a.message.clone(),
                tone: tone_str(a.tone),
                action_label: a.action_label.clone(),
            })
            .collect(),
    };

    let launcher_items = if state.overlay == OverlayMode::Launcher {
        state
            .launcher_results()
            .into_iter()
            .map(convert_launcher_item)
            .collect()
    } else {
        Vec::new()
    };

    let focused_context = if state.overlay == OverlayMode::ContextInspector {
        if let Some(ref custom) = state.inspected_context {
            Some(convert_inspected_context(custom.clone()))
        } else {
            state.focused_context().map(convert_context)
        }
    } else {
        None
    };

    let history_entries = state.history.entries();
    let history_count = history_entries.len();
    let history = if state.overlay == OverlayMode::History {
        history_entries
            .iter()
            .map(|e: &NavEntry| NavEntryDto {
                seq: e.seq,
                kind_label: e.kind.label().into(),
                locus_index: e.locus_index,
                panel_id: e.panel_id.0,
                title: e.title.clone(),
            })
            .collect()
    } else {
        Vec::new()
    };

    AppSnapshot {
        revision,
        active_locus: state.active_locus,
        locus_mru: state.locus_mru.iter().map(|id| id.0).collect(),
        overview_open: state.overview_open,
        overlay: overlay_str(state.overlay),
        launcher_query: state.launcher_query.clone(),
        launcher_selected: state.launcher_selected,
        launcher_items,
        loci,
        panels,
        focused_panel_id: focused_pid.map(|p| p.0),
        preview_panel_id: preview_pid.map(|p| p.0),
        fullscreen_panel_id: fullscreen_pid.map(|p| p.0),
        footer,
        focused_context,
        history,
        history_count,
        history_cursor: state.history.cursor(),
        can_nav_back: state.history.can_back(),
        can_nav_forward: state.history.can_forward(),
        effects_total: state.effects.records().len(),
        effects_failed: state.effects.failed_count(),
        pending_effects,
        mail_wake_seq,
        next_timer_delay_ms,
        last_error,
        restored_scrolls: BTreeMap::new(),
    }
}
