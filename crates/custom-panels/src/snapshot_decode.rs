//! Pure-Rust decoder and structural validator translating JSON emitted by custom panel JS
//! (`render`, `actions`, `context`) into a bounded, validated [`CustomPanelSnapshot`].

use std::collections::HashMap;

use serde_json::Value;
use superapp_core::{
    CustomAlign, CustomBarItem, CustomFontSize, CustomFontWeight, CustomInk, CustomJustify,
    CustomListDef, CustomListRowDef, CustomNodeKind, CustomPanelActionDef, CustomPanelBrick,
    CustomPanelSnapshot, CustomStyle, CustomSurface, CustomTabItem, CustomUiNode, FeedEntry,
    FilterTagDef, InlineStat, MetaEntry, NavTarget, SqlQuery, TextKind, TextRunBlock, Tone,
    parse_markdown_to_rich_doc,
};

pub const MAX_SNAPSHOT_JSON_BYTES: usize = 256 * 1024;
pub const MAX_UI_NODES: usize = 4_096;
pub const MAX_UI_DEPTH: usize = 32;
pub const MAX_LIST_ROWS: usize = 2_000;
pub const MAX_ACTIONS: usize = 16;

#[derive(Debug)]
pub struct DecodedSnapshot {
    pub snapshot: CustomPanelSnapshot,
    pub node_count: usize,
    pub warnings: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn decode_snapshot_json(
    panel_id: u64,
    slug: &str,
    arg: &str,
    generation: u64,
    version: i64,
    default_title: &str,
    default_width: u8,
    raw_json: &str,
) -> Result<DecodedSnapshot, String> {
    if raw_json.len() > MAX_SNAPSHOT_JSON_BYTES {
        return Err(format!(
            "render snapshot exceeds {} KiB cap ({} bytes)",
            MAX_SNAPSHOT_JSON_BYTES / 1024,
            raw_json.len()
        ));
    }
    let root: Value =
        serde_json::from_str(raw_json).map_err(|e| format!("invalid snapshot JSON: {e}"))?;
    let mut warnings = Vec::new();
    let mut total_nodes = 0usize;

    let bricks_val = root.get("bricks").ok_or("snapshot missing `bricks`")?;
    let bricks_arr = bricks_val
        .as_array()
        .ok_or("render() must return a Brick/UiNode or an array of Bricks/UiNodes")?;

    let mut bricks = Vec::with_capacity(bricks_arr.len());
    let mut header_title: Option<String> = None;

    for (idx, item) in bricks_arr.iter().enumerate() {
        if item.is_null() || item == &Value::Bool(false) {
            continue;
        }
        let brick = decode_brick(item, &mut total_nodes, &mut warnings)
            .map_err(|e| format!("brick[{idx}]: {e}"))?;
        if header_title.is_none()
            && let CustomPanelBrick::Header { ref title, .. } = brick
            && !title.trim().is_empty()
        {
            header_title = Some(title.clone());
        }
        bricks.push(brick);
    }

    let mut actions = Vec::new();
    if let Some(arr) = root.get("actions").and_then(Value::as_array) {
        if arr.len() > MAX_ACTIONS {
            warnings.push(format!(
                "actions() returned {} actions; truncated to {MAX_ACTIONS}",
                arr.len()
            ));
        }
        for act in arr.iter().take(MAX_ACTIONS) {
            if let Some(decoded) = decode_action(act)? {
                actions.push(decoded);
            }
        }
    }

    let context_obj = root.get("context").and_then(Value::as_object);
    let about = context_obj
        .and_then(|o| o.get("about"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut sql_queries = Vec::new();
    if let Some(arr) = context_obj
        .and_then(|o| o.get("sqlQueries"))
        .and_then(Value::as_array)
    {
        for q in arr.iter().take(16) {
            if let (Some(name), Some(sql)) = (
                q.get("name").and_then(Value::as_str),
                q.get("sql").and_then(Value::as_str),
            ) {
                sql_queries.push(SqlQuery {
                    name: name.to_string(),
                    sql: sql.to_string(),
                    rows_returned: q
                        .get("rowsReturned")
                        .or_else(|| q.get("rows_returned"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize,
                });
            }
        }
    }

    let title = header_title.unwrap_or_else(|| default_title.to_string());

    Ok(DecodedSnapshot {
        snapshot: CustomPanelSnapshot {
            panel_id,
            slug: slug.to_string(),
            arg: arg.to_string(),
            generation,
            version,
            title,
            about,
            width_units: default_width.clamp(4, 12),
            bricks,
            actions,
            sql_queries,
            error: None,
        },
        node_count: total_nodes,
        warnings,
    })
}

fn decode_tone(raw: Option<&str>) -> Tone {
    match raw.unwrap_or("neutral").to_ascii_lowercase().as_str() {
        "strong" => Tone::Strong,
        "signal" => Tone::Signal,
        "alert" | "danger" | "error" => Tone::Alert,
        _ => Tone::Neutral,
    }
}

fn decode_nav_target(v: &Value) -> Option<NavTarget> {
    let obj = v.as_object()?;
    let kind = obj.get("kind").and_then(Value::as_str)?.trim();
    if kind.is_empty() {
        return None;
    }
    let arg = obj.get("arg").and_then(Value::as_str).unwrap_or("");
    let label = obj.get("label").and_then(Value::as_str).unwrap_or(kind);
    Some(NavTarget::new(kind, arg, label))
}

fn decode_action(v: &Value) -> Result<Option<CustomPanelActionDef>, String> {
    let Some(obj) = v.as_object() else {
        return Ok(None);
    };
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .ok_or("action missing string `id`")?
        .trim();
    let label = obj
        .get("label")
        .and_then(Value::as_str)
        .ok_or("action missing string `label`")?
        .trim();
    let cb = obj
        .get("callbackId")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("action '{id}' missing `onRun` callback"))?;
    if id.is_empty() || label.is_empty() {
        return Err("action `id` and `label` must be non-empty".into());
    }
    Ok(Some(CustomPanelActionDef {
        id: id.to_string(),
        label: label.to_string(),
        shortcut: obj
            .get("shortcut")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        tone: decode_tone(obj.get("tone").and_then(Value::as_str)),
        enabled: obj.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        description: obj
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        callback_id: cb,
    }))
}

fn decode_brick(
    v: &Value,
    total_nodes: &mut usize,
    warnings: &mut Vec<String>,
) -> Result<CustomPanelBrick, String> {
    let obj = v.as_object().ok_or("expected object node")?;
    let brick_type = obj
        .get("$brick")
        .and_then(Value::as_str)
        .unwrap_or("custom");

    match brick_type {
        "header" => {
            let title = obj
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut stats = Vec::new();
            if let Some(arr) = obj.get("stats").and_then(Value::as_array) {
                for s in arr.iter().take(8) {
                    if let (Some(label), Some(value)) = (
                        s.get("label").and_then(Value::as_str),
                        s.get("value").and_then(Value::as_str),
                    ) {
                        stats.push(InlineStat {
                            label: label.to_string(),
                            value: value.to_string(),
                            tone: decode_tone(s.get("tone").and_then(Value::as_str)),
                        });
                    }
                }
            }
            Ok(CustomPanelBrick::Header { title, stats })
        }
        "listView" => {
            let id = obj
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("list")
                .to_string();
            let placeholder = obj
                .get("placeholder")
                .and_then(Value::as_str)
                .unwrap_or("Filter…")
                .to_string();
            let columns: Vec<String> = obj
                .get("columns")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let mut tags = Vec::new();
            if let Some(arr) = obj.get("tags").and_then(Value::as_array) {
                for t in arr {
                    let Some(name) = t.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let desc = t
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if let Some(vals) = t.get("values").and_then(Value::as_array) {
                        let suggestions: Vec<String> = vals
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect();
                        tags.push(FilterTagDef::valued(name, desc, suggestions));
                    } else {
                        tags.push(FilterTagDef::boolean(name, desc));
                    }
                }
            }
            let raw_rows = obj
                .get("rows")
                .and_then(Value::as_array)
                .ok_or("listView missing `rows` array")?;
            if raw_rows.len() > MAX_LIST_ROWS {
                warnings.push(format!(
                    "listView '{id}' had {} rows; truncated to {MAX_LIST_ROWS}",
                    raw_rows.len()
                ));
            }
            let mut rows = Vec::with_capacity(raw_rows.len().min(MAX_LIST_ROWS));
            for (i, r) in raw_rows.iter().take(MAX_LIST_ROWS).enumerate() {
                let Some(ro) = r.as_object() else { continue };
                let key = ro
                    .get("key")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("row-{i}"));
                let title = ro
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let subtitle = ro
                    .get("subtitle")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let meta = ro
                    .get("meta")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let badge = ro.get("badge").and_then(Value::as_object).and_then(|b| {
                    let lbl = b.get("label").and_then(Value::as_str)?;
                    Some((lbl.to_string(), decode_tone(b.get("tone").and_then(Value::as_str))))
                });
                let cells: Vec<String> = ro
                    .get("cells")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|c| match c {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let bool_tags: Vec<String> = ro
                    .get("boolTags")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let mut field_tags: HashMap<String, Vec<String>> = HashMap::new();
                if let Some(ft) = ro.get("fieldTags").and_then(Value::as_object) {
                    for (k, fv) in ft {
                        if let Some(arr) = fv.as_array() {
                            field_tags.insert(
                                k.clone(),
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect(),
                            );
                        } else if let Some(s) = fv.as_str() {
                            field_tags.insert(k.clone(), vec![s.to_string()]);
                        }
                    }
                }
                rows.push(CustomListRowDef {
                    key,
                    title,
                    subtitle,
                    meta,
                    badge,
                    unread: ro.get("unread").and_then(Value::as_bool).unwrap_or(false),
                    starred: ro.get("starred").and_then(Value::as_bool).unwrap_or(false),
                    checked: ro.get("checked").and_then(Value::as_bool),
                    cells,
                    bool_tags,
                    field_tags,
                    search_blob: ro
                        .get("searchBlob")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    target: ro.get("target").and_then(decode_nav_target),
                });
            }
            Ok(CustomPanelBrick::ListView(CustomListDef {
                id,
                placeholder,
                columns,
                tags,
                rows,
                on_open: obj.get("onOpen").and_then(Value::as_u64),
                on_select: obj.get("onSelect").and_then(Value::as_u64),
            }))
        }
        "meta" => {
            let mut entries = Vec::new();
            if let Some(arr) = obj.get("entries").and_then(Value::as_array) {
                for e in arr {
                    let Some(eo) = e.as_object() else { continue };
                    let key = eo
                        .get("key")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let value = eo
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let link = eo.get("link").and_then(decode_nav_target);
                    entries.push(MetaEntry { key, value, link });
                }
            }
            Ok(CustomPanelBrick::Meta(entries))
        }
        "richDoc" => {
            let md = obj
                .get("markdown")
                .and_then(Value::as_str)
                .unwrap_or("");
            Ok(CustomPanelBrick::RichDocument(parse_markdown_to_rich_doc(md)))
        }
        "textBlock" => {
            let mut runs = Vec::new();
            if let Some(arr) = obj.get("runs").and_then(Value::as_array) {
                for r in arr {
                    let Some(ro) = r.as_object() else { continue };
                    let content = ro
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let kind = match ro.get("kind").and_then(Value::as_str).unwrap_or("body") {
                        "subheading" => TextKind::Subheading,
                        "quote" => TextKind::Quote,
                        "code" => TextKind::Code {
                            language: ro
                                .get("language")
                                .and_then(Value::as_str)
                                .unwrap_or("text")
                                .to_string(),
                            caption: ro
                                .get("caption")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        },
                        "callout" => TextKind::Callout(decode_tone(
                            ro.get("tone").and_then(Value::as_str),
                        )),
                        _ => TextKind::Body,
                    };
                    runs.push(TextRunBlock { kind, content });
                }
            }
            Ok(CustomPanelBrick::Text(runs))
        }
        "feed" => {
            let mut entries = Vec::new();
            if let Some(arr) = obj.get("entries").and_then(Value::as_array) {
                for (i, e) in arr.iter().take(200).enumerate() {
                    let Some(eo) = e.as_object() else { continue };
                    let id = eo
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("feed-{i}"));
                    let author = eo
                        .get("author")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let role = eo
                        .get("role")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let ts = eo
                        .get("timestamp")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let body = eo
                        .get("body")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let emphasized = eo
                        .get("emphasized")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    entries.push(FeedEntry::plain(id, author, role, ts, body, emphasized));
                }
            }
            Ok(CustomPanelBrick::Feed(entries))
        }
        "custom" => {
            let node = decode_custom_node(v, 1, total_nodes)?;
            Ok(CustomPanelBrick::Custom(node))
        }
        other => Err(format!("unknown brick type '{other}'")),
    }
}

fn decode_style(v: Option<&Value>) -> CustomStyle {
    let Some(obj) = v.and_then(Value::as_object) else {
        return CustomStyle::default();
    };
    let surface = match obj.get("surface").and_then(Value::as_str).unwrap_or("") {
        "surface" => CustomSurface::Surface,
        "inset" => CustomSurface::Inset,
        "cursor" => CustomSurface::Cursor,
        _ => CustomSurface::Transparent,
    };
    let ink = match obj.get("ink").and_then(Value::as_str).unwrap_or("") {
        "secondary" => CustomInk::Secondary,
        "muted" => CustomInk::Muted,
        "inverse" => CustomInk::Inverse,
        _ => CustomInk::Default,
    };
    let font_size = match obj.get("size").and_then(Value::as_str).unwrap_or("") {
        "xs" => CustomFontSize::Xs,
        "sm" => CustomFontSize::Sm,
        "lg" => CustomFontSize::Lg,
        "xl" => CustomFontSize::Xl,
        "display" => CustomFontSize::Display,
        _ => CustomFontSize::Md,
    };
    let font_weight = match obj.get("weight").and_then(Value::as_str).unwrap_or("") {
        "light" => CustomFontWeight::Light,
        "medium" => CustomFontWeight::Medium,
        "semibold" | "bold" => CustomFontWeight::Semibold,
        _ => CustomFontWeight::Regular,
    };
    let align = match obj.get("align").and_then(Value::as_str).unwrap_or("") {
        "center" => CustomAlign::Center,
        "end" => CustomAlign::End,
        "stretch" => CustomAlign::Stretch,
        _ => CustomAlign::Start,
    };
    let justify = match obj.get("justify").and_then(Value::as_str).unwrap_or("") {
        "center" => CustomJustify::Center,
        "end" => CustomJustify::End,
        "between" | "space_between" => CustomJustify::SpaceBetween,
        _ => CustomJustify::Start,
    };
    let p_all = obj.get("p").and_then(Value::as_u64).map(|n| n as u16);
    let pad_x = obj
        .get("px")
        .and_then(Value::as_u64)
        .map(|n| n as u16)
        .or(p_all)
        .unwrap_or(0);
    let pad_y = obj
        .get("py")
        .and_then(Value::as_u64)
        .map(|n| n as u16)
        .or(p_all)
        .unwrap_or(0);
    let gap = obj.get("gap").and_then(Value::as_u64).unwrap_or(0) as u16;
    let radius = obj.get("radius").and_then(Value::as_u64).unwrap_or(0) as u16;
    let flex_weight = obj
        .get("flexWeight")
        .or_else(|| obj.get("flex_weight"))
        .or_else(|| obj.get("flex"))
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_f64().map(|f| f.round() as u64))
                .or_else(|| v.as_bool().and_then(|b| b.then_some(1)))
        })
        .filter(|&w| w > 0)
        .map(|w| w.clamp(1, 12) as u8);

    CustomStyle {
        surface,
        ink,
        tone: decode_tone(obj.get("tone").and_then(Value::as_str)),
        font_size,
        font_weight,
        mono: obj.get("mono").and_then(Value::as_bool).unwrap_or(false),
        truncate: obj
            .get("truncate")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        gap_px: CustomStyle::clamp_space(gap),
        pad_x_px: CustomStyle::clamp_space(pad_x),
        pad_y_px: CustomStyle::clamp_space(pad_y),
        border: obj.get("border").and_then(Value::as_bool).unwrap_or(false),
        radius_px: CustomStyle::clamp_radius(radius),
        flex_weight,
        fill_width: obj
            .get("fillWidth")
            .or_else(|| obj.get("fill_width"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        align,
        justify,
    }
}

fn decode_custom_node(
    v: &Value,
    depth: usize,
    total_nodes: &mut usize,
) -> Result<CustomUiNode, String> {
    if depth > MAX_UI_DEPTH {
        return Err(format!("UI tree exceeds max nesting depth ({MAX_UI_DEPTH})"));
    }
    *total_nodes += 1;
    if *total_nodes > MAX_UI_NODES {
        return Err(format!("UI tree exceeds max node count ({MAX_UI_NODES})"));
    }
    let obj = v.as_object().ok_or("expected UI node object")?;
    let node_type = obj
        .get("node")
        .and_then(Value::as_str)
        .ok_or("custom UI node missing `node` kind")?;
    let id = obj.get("id").and_then(Value::as_str).map(str::to_string);
    let style = decode_style(obj.get("style"));

    let mut children = Vec::new();
    if let Some(arr) = obj.get("children").and_then(Value::as_array) {
        for c in arr {
            if c.is_null() || c == &Value::Bool(false) {
                continue;
            }
            children.push(decode_custom_node(c, depth + 1, total_nodes)?);
        }
    }

    let kind = match node_type {
        "col" => CustomNodeKind::Column,
        "row" => CustomNodeKind::Row,
        "wrap" => CustomNodeKind::Wrap,
        "card" => CustomNodeKind::Card {
            on_click: obj.get("onClick").and_then(Value::as_u64),
        },
        "scroll" => CustomNodeKind::Scroll {
            max_height_px: obj
                .get("maxHeightPx")
                .and_then(Value::as_u64)
                .map(|h| h.clamp(60, 2400) as u16),
        },
        "divider" => CustomNodeKind::Divider,
        "spacer" => CustomNodeKind::Spacer {
            size_px: obj
                .get("sizePx")
                .and_then(Value::as_u64)
                .unwrap_or(8)
                .clamp(2, 64) as u16,
        },
        "text" => CustomNodeKind::Text {
            text: obj
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            selectable: obj
                .get("selectable")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        },
        "metric" => CustomNodeKind::Metric {
            label: obj
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            value: obj
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            detail: obj
                .get("detail")
                .and_then(Value::as_str)
                .map(str::to_string),
            tone: decode_tone(obj.get("tone").and_then(Value::as_str)),
        },
        "badge" => CustomNodeKind::Badge {
            label: obj
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            tone: decode_tone(obj.get("tone").and_then(Value::as_str)),
        },
        "progress" => {
            let value = obj.get("value").and_then(Value::as_f64).unwrap_or(0.0);
            let max = obj
                .get("max")
                .and_then(Value::as_f64)
                .unwrap_or(100.0)
                .max(0.0001);
            let frac = (value / max).clamp(0.0, 1.0);
            CustomNodeKind::Progress {
                value_permille: (frac * 1000.0).round() as u16,
                label: obj
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                tone: decode_tone(obj.get("tone").and_then(Value::as_str)),
            }
        }
        "barChart" => {
            let mut items = Vec::new();
            if let Some(arr) = obj.get("items").and_then(Value::as_array) {
                for it in arr.iter().take(64) {
                    let Some(io) = it.as_object() else { continue };
                    items.push(CustomBarItem {
                        label: io
                            .get("label")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        value: io
                            .get("value")
                            .and_then(|v| {
                                v.as_i64()
                                    .or_else(|| v.as_f64().map(|f| f.round() as i64))
                            })
                            .unwrap_or(0),
                        detail: io
                            .get("detail")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        tone: decode_tone(io.get("tone").and_then(Value::as_str)),
                    });
                }
            }
            CustomNodeKind::BarChart {
                items,
                max_value: obj.get("max").and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_f64().map(|f| f.round() as i64))
                }),
            }
        }
        "sparkline" => {
            let values: Vec<i64> = obj
                .get("values")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .take(128)
                        .filter_map(|n| {
                            n.as_i64()
                                .or_else(|| n.as_f64().map(|f| f.round() as i64))
                        })
                        .collect()
                })
                .unwrap_or_default();
            CustomNodeKind::Sparkline {
                values,
                label: obj
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                tone: decode_tone(obj.get("tone").and_then(Value::as_str)),
            }
        }
        "spinner" => CustomNodeKind::Spinner {
            label: obj
                .get("label")
                .and_then(Value::as_str)
                .map(str::to_string),
        },
        "button" => {
            let label = obj
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("Button")
                .to_string();
            let on_click = obj
                .get("onClick")
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("button '{label}' requires an `onClick` callback"))?;
            CustomNodeKind::Button {
                label,
                tone: decode_tone(obj.get("tone").and_then(Value::as_str)),
                disabled: obj
                    .get("disabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                on_click,
            }
        }
        "toggle" => {
            let label = obj
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let on_change = obj
                .get("onChange")
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("toggle '{label}' requires an `onChange` callback"))?;
            CustomNodeKind::Toggle {
                label,
                checked: obj
                    .get("checked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                disabled: obj
                    .get("disabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                on_change,
            }
        }
        "tabs" => {
            let mut items = Vec::new();
            if let Some(arr) = obj.get("items").and_then(Value::as_array) {
                for it in arr.iter().take(16) {
                    if let (Some(tid), Some(lbl)) = (
                        it.get("id").and_then(Value::as_str),
                        it.get("label").and_then(Value::as_str),
                    ) {
                        items.push(CustomTabItem {
                            id: tid.to_string(),
                            label: lbl.to_string(),
                        });
                    }
                }
            }
            let on_select = obj
                .get("onSelect")
                .and_then(Value::as_u64)
                .ok_or("tabs() requires an `onSelect` callback")?;
            CustomNodeKind::Tabs {
                items,
                active_id: obj
                    .get("activeId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                on_select,
            }
        }
        "input" => {
            let input_id = obj
                .get("inputId")
                .and_then(Value::as_str)
                .ok_or("input() requires a non-empty string `id`")?
                .trim()
                .to_string();
            if input_id.is_empty() {
                return Err("input() requires a non-empty string `id`".into());
            }
            CustomNodeKind::Input {
                input_id,
                value: obj
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                placeholder: obj
                    .get("placeholder")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                multiline: obj
                    .get("multiline")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                on_change: obj.get("onChange").and_then(Value::as_u64),
                on_submit: obj.get("onSubmit").and_then(Value::as_u64),
            }
        }
        other => return Err(format!("unknown custom UI node kind '{other}'")),
    };

    Ok(CustomUiNode {
        id,
        kind,
        style,
        children,
    })
}

/// Renders a concise indented debug outline of a snapshot (returned by `custom_panels.check`).
pub fn format_debug_tree(snap: &CustomPanelSnapshot) -> String {
    let mut out = format!("Panel custom.{} (title: \"{}\")\n", snap.slug, snap.title);
    for b in &snap.bricks {
        match b {
            CustomPanelBrick::Header { title, stats } => {
                out.push_str(&format!("  Header(\"{title}\", stats={})\n", stats.len()));
            }
            CustomPanelBrick::ListView(lv) => {
                out.push_str(&format!(
                    "  ListView(id=\"{}\", rows={}, cols={})\n",
                    lv.id,
                    lv.rows.len(),
                    lv.columns.len()
                ));
            }
            CustomPanelBrick::Meta(entries) => {
                out.push_str(&format!("  Meta(entries={})\n", entries.len()));
            }
            CustomPanelBrick::Text(runs) => {
                out.push_str(&format!("  Text(runs={})\n", runs.len()));
            }
            CustomPanelBrick::RichDocument(doc) => {
                out.push_str(&format!("  RichDocument(blocks={})\n", doc.blocks.len()));
            }
            CustomPanelBrick::Feed(entries) => {
                out.push_str(&format!("  Feed(entries={})\n", entries.len()));
            }
            CustomPanelBrick::Custom(node) => {
                format_custom_node(node, 1, &mut out);
            }
        }
    }
    if !snap.actions.is_empty() {
        let names: Vec<&str> = snap.actions.iter().map(|a| a.id.as_str()).collect();
        out.push_str(&format!("  Actions: [{}]\n", names.join(", ")));
    }
    out
}

fn format_custom_node(node: &CustomUiNode, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    let desc = match &node.kind {
        CustomNodeKind::Column => "col".into(),
        CustomNodeKind::Row => "row".into(),
        CustomNodeKind::Wrap => "wrap".into(),
        CustomNodeKind::Card { .. } => "card".into(),
        CustomNodeKind::Scroll { .. } => "scroll".into(),
        CustomNodeKind::Divider => "divider".into(),
        CustomNodeKind::Spacer { size_px } => format!("spacer({size_px}px)"),
        CustomNodeKind::Text { text, .. } => {
            let preview: String = text.chars().take(40).collect();
            format!("text(\"{preview}\")")
        }
        CustomNodeKind::Metric { label, value, .. } => format!("metric({label}={value})"),
        CustomNodeKind::Badge { label, .. } => format!("badge({label})"),
        CustomNodeKind::Progress { value_permille, .. } => {
            format!("progress({:.0}%)", *value_permille as f32 / 10.0)
        }
        CustomNodeKind::BarChart { items, .. } => format!("barChart(items={})", items.len()),
        CustomNodeKind::Sparkline { values, .. } => format!("sparkline(pts={})", values.len()),
        CustomNodeKind::Spinner { .. } => "spinner".into(),
        CustomNodeKind::Button { label, .. } => format!("button(\"{label}\")"),
        CustomNodeKind::Toggle { label, checked, .. } => format!("toggle(\"{label}\", {checked})"),
        CustomNodeKind::Tabs {
            items, active_id, ..
        } => format!("tabs(count={}, active=\"{active_id}\")", items.len()),
        CustomNodeKind::Input { input_id, .. } => format!("input(id=\"{input_id}\")"),
    };
    out.push_str(&format!("{pad}{desc}\n"));
    for c in &node.children {
        format_custom_node(c, indent + 1, out);
    }
}
