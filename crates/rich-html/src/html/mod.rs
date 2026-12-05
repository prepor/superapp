//! Omamail-based pure-Rust HTML email engine producing native `RichDoc` trees
//! (Reader View + Original View) and sanitized browser / rich-quote HTML.

pub mod original;
pub mod policy;
pub mod reader;
pub mod sanitize;
pub mod tree;

use superapp_core::ui::{DocMode, RichDoc};

pub use original::{build_original_doc, build_original_doc_with_options};
pub use policy::{
    is_public_ip, is_public_url, normalize_cid, resolve_url_with_base, sanitize_href_with_base,
    sanitize_media_url, url_hash,
};
pub use reader::{
    HtmlOptions, ImageResolver, PreparedDoc, build_reader_doc, build_reader_doc_with_options,
};
pub use sanitize::{extract_cid_refs, sanitize_for_browser, sanitize_quoted_html};

/// Bump whenever HTML->RichDoc logic changes so cached SQLite docs rebuild from raw source.
pub const DOC_VERSION: u32 = 5;

/// True when `raw` appears to contain genuine HTML markup (as opposed to plain text
/// that JMAP RFC 8621 `htmlBody` mirrored from a `text/plain` part).
pub fn looks_like_html(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    const TAGS: [&str; 22] = [
        "<!doctype", "<html", "<head", "<body", "<div", "<p>", "<p ", "<br",
        "<table", "<tr", "<td", "<span", "<a ", "<img", "<style", "<blockquote",
        "<ul", "<ol", "<li", "<h1", "<h2", "<h3",
    ];
    TAGS.iter().any(|t| lower.contains(t))
}

/// Parses raw HTML into a native `RichDoc` with explicit options (`base_url`, `allow_media`),
/// returning both the native document and discovered public remote image/poster URLs.
pub fn parse_html_with_options(
    raw_html: &str,
    mode: DocMode,
    resolver: &ImageResolver,
    opts: &HtmlOptions,
) -> PreparedDoc {
    let Ok(root) = tree::parse(raw_html) else {
        return PreparedDoc {
            doc: RichDoc {
                mode,
                fallback_note: Some("Document HTML exceeded size limit · Press O to open in browser".into()),
                blocks: Vec::new(),
            },
            remote_image_urls: Vec::new(),
            inline_data_uris: Vec::new(),
        };
    };
    match mode {
        DocMode::Reader => build_reader_doc_with_options(&root, resolver, opts),
        DocMode::Original => build_original_doc_with_options(&root, resolver, opts),
    }
}

/// Parses raw email HTML into a native `RichDoc`,
/// returning both the native document and discovered public remote image URLs.
pub fn parse_email_html(raw_html: &str, mode: DocMode, resolver: &ImageResolver) -> PreparedDoc {
    parse_html_with_options(raw_html, mode, resolver, &HtmlOptions::default())
}

/// Extracts clean plain text from HTML for snippets, search indexing, and plain-text fallbacks.
pub fn html_to_plain_text(raw_html: &str) -> String {
    let prepared = parse_email_html(raw_html, DocMode::Reader, &ImageResolver::default());
    rich_doc_to_plain(&prepared.doc)
}

pub fn rich_doc_to_plain(doc: &RichDoc) -> String {
    let mut out = String::new();
    append_blocks_plain(&doc.blocks, &mut out);
    out.trim().to_string()
}

fn append_blocks_plain(blocks: &[superapp_core::ui::DocBlock], out: &mut String) {
    use superapp_core::ui::{DocBlock, InlineSpan};
    for block in blocks {
        match block {
            DocBlock::Paragraph { spans, .. } | DocBlock::Heading { spans, .. } => {
                for s in spans {
                    match s {
                        InlineSpan::Text { text, .. } => out.push_str(text),
                        InlineSpan::LineBreak => out.push('\n'),
                        InlineSpan::InlineImage { alt, .. } if !alt.is_empty() => out.push_str(alt),
                        InlineSpan::InlineImage { .. } => {}
                    }
                }
                out.push_str("\n\n");
            }
            DocBlock::Quote { blocks, .. } => {
                let mut q = String::new();
                append_blocks_plain(blocks, &mut q);
                for line in q.trim().lines() {
                    out.push_str("> ");
                    out.push_str(line);
                    out.push('\n');
                }
                out.push('\n');
            }
            DocBlock::List { ordered, items } => {
                for (i, item) in items.iter().enumerate() {
                    let mut buf = String::new();
                    append_blocks_plain(item, &mut buf);
                    let bullet = if *ordered {
                        format!("{}. ", i + 1)
                    } else {
                        "• ".into()
                    };
                    out.push_str(&bullet);
                    out.push_str(buf.trim());
                    out.push('\n');
                }
                out.push('\n');
            }
            DocBlock::CodeBlock { text } => {
                out.push_str(text);
                out.push_str("\n\n");
            }
            DocBlock::Rule => out.push_str("---\n\n"),
            DocBlock::Image { alt, .. } if !alt.is_empty() => {
                out.push_str(alt);
                out.push_str("\n\n");
            }
            DocBlock::Image { .. } => {}
            DocBlock::Table { headers, rows } => {
                let write_row = |cells: &[Vec<InlineSpan>], dst: &mut String| {
                    for (i, cell) in cells.iter().enumerate() {
                        if i > 0 {
                            dst.push_str(" | ");
                        }
                        for s in cell {
                            if let InlineSpan::Text { text, .. } = s {
                                dst.push_str(text);
                            }
                        }
                    }
                    dst.push('\n');
                };
                if !headers.is_empty() {
                    write_row(headers, out);
                }
                for row in rows {
                    write_row(row, out);
                }
                out.push('\n');
            }
            DocBlock::Card { blocks, .. } => append_blocks_plain(blocks, out),
            DocBlock::Columns { cols } => {
                for col in cols {
                    append_blocks_plain(col, out);
                }
            }
            DocBlock::ButtonLink { label, href, .. } => {
                out.push_str(label);
                out.push_str(" (");
                out.push_str(href);
                out.push_str(")\n\n");
            }
            DocBlock::Media { .. } => {
                // Intentionally omitted from plain-text snippets & FTS so "Open video ↗ (url)"
                // boilerplate never pollutes search results or article previews.
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use superapp_core::ui::{DocBlock, InlineSpan};

    #[test]
    fn reader_strips_preheaders_trackers_and_scripts() {
        let html = r#"
            <html><head><title>Hidden</title><style>.x{color:red}</style></head>
            <body>
              <div style="display:none;max-height:0;overflow:hidden">Secret preheader &zwnj;&nbsp;&zwnj;</div>
              <script>alert('xss')</script>
              <img src="https://track.example.com/open.gif" width="1" height="1" alt="tracker">
              <div style="font-size:28px">Quarterly Release</div>
              <p>Hello <a href="&#104;ttps://127.0.0.1/evil">local</a> and <a href="https://example.com/notes">notes</a>.</p>
              <img src="https://cdn.example.com/hero.png" width="600" height="320" alt="Hero chart">
            </body></html>
        "#;
        let out = parse_email_html(html, DocMode::Reader, &ImageResolver::default());
        let plain = rich_doc_to_plain(&out.doc);
        assert!(!plain.contains("Secret preheader"), "preheader leaked: {plain}");
        assert!(!plain.contains("alert"), "script leaked: {plain}");
        assert!(!plain.contains("tracker"), "tracking pixel leaked: {plain}");
        assert!(matches!(&out.doc.blocks[0], DocBlock::Heading { level: 2, .. }));
        assert_eq!(out.remote_image_urls, vec!["https://cdn.example.com/hero.png"]);
        // Localhost link lost href, public link kept href
        let para_spans = match &out.doc.blocks[1] {
            DocBlock::Paragraph { spans, .. } => spans,
            other => panic!("expected paragraph, got {other:?}"),
        };
        assert!(para_spans.iter().any(|s| matches!(s, InlineSpan::Text { text, link: None, .. } if text.contains("local"))));
        assert!(para_spans.iter().any(|s| matches!(s, InlineSpan::Text { text, link: Some(href), .. } if text == "notes" && href == "https://example.com/notes")));
    }

    #[test]
    fn original_preserves_cards_cta_buttons_columns_and_clamps_contrast() {
        let html = r##"
            <table bgcolor="#111111" style="padding:16px;border-radius:8px">
              <tr><td style="color:#151515">Dark text on dark card gets lightened</td></tr>
              <tr><td><a href="https://example.com/pay" style="background-color:#1a56db;color:#1a56db">Pay Invoice</a></td></tr>
            </table>
            <table>
              <tr>
                <td><img src="https://cdn.example.com/a.jpg" width="240" height="160" alt="A"><p>Story A</p></td>
                <td><img src="https://cdn.example.com/b.jpg" width="240" height="160" alt="B"><p>Story B</p></td>
              </tr>
            </table>
        "##;
        let out = parse_email_html(html, DocMode::Original, &ImageResolver::default());
        assert_eq!(out.doc.mode, DocMode::Original);
        let has_card = out.doc.blocks.iter().any(|b| matches!(b, DocBlock::Card { bg: Some(0x111111), fg: Some(0xFFFFFF), .. }));
        assert!(has_card, "expected dark card with contrast-clamped white fg: {:?}", out.doc.blocks);
        let has_columns = out.doc.blocks.iter().any(|b| matches!(b, DocBlock::Columns { cols } if cols.len() == 2));
        assert!(has_columns, "expected 2-column story row: {:?}", out.doc.blocks);
    }

    #[test]
    fn reader_collapses_gmail_quotes_and_preserves_data_tables() {
        let html = r#"
            <p>Sounds great, see numbers below:</p>
            <table>
              <tr><th>Item</th><th>Qty</th><th>Total</th></tr>
              <tr><td>Keyboard</td><td>1</td><td>$180</td></tr>
              <tr><td>Cable</td><td>2</td><td>$24</td></tr>
            </table>
            <div class="gmail_quote"><div>On Mon, Alice wrote:</div><blockquote>Previous reply</blockquote></div>
        "#;
        let out = parse_email_html(html, DocMode::Reader, &ImageResolver::default());
        assert!(out.doc.blocks.iter().any(|b| matches!(b, DocBlock::Table { headers, rows } if headers.len() == 3 && rows.len() == 2)));
        assert!(out.doc.blocks.iter().any(|b| matches!(b, DocBlock::Quote { expanded: false, collapsed_label: Some(_), .. })));
    }

    #[test]
    fn browser_and_quote_sanitizers_strip_xss_and_preserve_cid() {
        let raw = r#"<html><body><script>evil()</script><p onclick="bad()">Hi</p><img src="cid:logo@app" width="120"></body></html>"#;
        let quoted = sanitize_quoted_html(raw);
        assert!(!quoted.contains("script") && !quoted.contains("onclick"));
        assert!(quoted.contains("cid:logo@app"));
        assert_eq!(extract_cid_refs(&quoted), vec!["logo@app"]);

        let mut cids = std::collections::HashMap::new();
        cids.insert("logo@app".into(), "data:image/png;base64,iVBORw0KGgo=".into());
        let browser = sanitize_for_browser("Test", raw, &cids);
        assert!(browser.contains("Content-Security-Policy"));
        assert!(browser.contains("data:image/png;base64,"));
        assert!(!browser.contains("evil()"));
    }

    #[test]
    fn regression_utf8_data_uri_style_mxss_and_single_entity_escaping() {
        // 1. Crafted non-ASCII data URI across byte offset 64 must never panic.
        let crafted = format!(
            "data:image/png;base64,{}éééééééééééé",
            "A".repeat(40)
        );
        assert!(!policy::is_raster_data_image(&crafted));

        // 2. Style breakout mXSS (`</styurl(x)le><meta ...>`) is neutralized cleanly.
        let mxss = r#"<style></styurl(x)le><meta http-equiv="refresh" content="0;url=https://evil.example/"></style><p>Safe &amp; sound <a href="https://example.com/?a=1&amp;b=2">link</a></p>"#;
        let browser = sanitize_for_browser("Security", mxss, &std::collections::HashMap::new());
        assert!(!browser.contains("<meta http-equiv=\"refresh\""), "meta breakout leaked: {browser}");
        assert!(!browser.contains("</style><meta"), "style tag breakout leaked: {browser}");
        assert!(!browser.contains("&amp;amp;"), "double-escaped entity in browser HTML: {browser}");
        assert!(browser.contains("Safe &amp; sound"), "entity missing: {browser}");
        assert!(browser.contains("?a=1&amp;b=2"), "href query corrupted: {browser}");

        let quoted = sanitize_quoted_html(mxss);
        assert!(!quoted.contains("&amp;amp;"), "double-escaped entity in quoted HTML: {quoted}");
        assert!(quoted.contains("Safe &amp; sound"));
    }

    #[test]
    fn real_world_transaction_summary_and_product_grid_preserve_aspect_ratios_columns_headings_and_ctas()
    {
        // 1. Stripe Link-style financial summary:
        //    - hidden <td> preheader with U+2007 padding MUST be stripped
        //    - width="72" logo with 1255x512 cached PNG MUST compute proportional 72x29 (NOT 72x512!)
        //    - empty spacer table MUST NOT render as DocBlock::Table
        //    - 18px font-weight:500 heading MUST become DocBlock::Heading
        //    - transaction row [40x40 icon | Merchant + Date | right-aligned €214.20] MUST become 3-col Columns
        //    - <td class="st-Button-area"><a role="button"> MUST become DocBlock::ButtonLink
        let mut resolver = ImageResolver::default();
        let logo_url = "https://cdn.example.com/logo.png";
        let icon_url = "https://cdn.example.com/merchant.png";
        let hero_url = "https://cdn.example.com/hero.png";
        let prod_url = "https://cdn.example.com/prod.jpg";
        resolver
            .remote_cache
            .insert(url_hash(logo_url), ("/tmp/logo.png".into(), 1255, 512));
        resolver
            .remote_cache
            .insert(url_hash(icon_url), ("/tmp/m.png".into(), 580, 580));
        resolver
            .remote_cache
            .insert(url_hash(hero_url), ("/tmp/hero.png".into(), 1200, 900));
        resolver
            .remote_cache
            .insert(url_hash(prod_url), ("/tmp/prod.jpg".into(), 1143, 1600));

        let link_html = format!(
            r##"
            <table class="st-Preheader"><tr><td style="display:none !important;opacity:0;max-height:0">
              View last month's activity &#8199;&#8199;&#8199;&#8199;
            </td></tr></table>
            <img src="{logo_url}" width="72" alt="Link">
            <table><tr><td>&nbsp;</td><td></td></tr><tr><td><img src="{icon_url}" width="40" height="40"></td><td></td></tr><tr><td></td></tr></table>
            <div style="font-size:18px;font-weight:500">Your November activity</div>
            <table><tr>
              <td style="width:40px"><img src="{icon_url}" width="40" height="40" style="border-radius:12px" alt="Anthropic logo"></td>
              <td style="width:16px"></td>
              <td><div>Anthropic</div><div>Renewed Nov 2</div></td>
              <td style="width:16px"></td>
              <td align="right"><div>€214.20</div></td>
            </tr></table>
            <table><tr>
              <td class="st-Button-area" style="background-color:#f5f5f5;border-radius:16px">
                <a role="button" href="https://app.link.com/activity">View details</a>
              </td>
            </tr></table>
            "##
        );
        let link_reader = parse_email_html(&link_html, DocMode::Reader, &resolver);
        let link_plain = rich_doc_to_plain(&link_reader.doc);
        assert!(
            !link_plain.contains("View last month"),
            "hidden <td> preheader must be stripped: {link_plain}"
        );
        assert!(
            link_reader.doc.blocks.iter().any(|b| matches!(
                b,
                DocBlock::Image { width: Some(72), height: Some(29), is_avatar: false, .. }
            )),
            "logo with width=72 and 1255x512 cache must resolve to 72x29, got: {:?}",
            link_reader.doc.blocks
        );
        assert!(
            !link_reader
                .doc
                .blocks
                .iter()
                .any(|b| matches!(b, DocBlock::Table { .. })),
            "empty spacer layout table must not render as bordered Table: {:?}",
            link_reader.doc.blocks
        );
        assert!(
            link_reader
                .doc
                .blocks
                .iter()
                .any(|b| matches!(b, DocBlock::Heading { level: 3, .. })),
            "18px weight-500 heading must become Heading(3): {:?}",
            link_reader.doc.blocks
        );
        assert!(
            link_reader
                .doc
                .blocks
                .iter()
                .any(|b| matches!(b, DocBlock::Columns { cols } if cols.len() == 3)),
            "transaction row must parse as 3-column Columns: {:?}",
            link_reader.doc.blocks
        );
        assert!(
            link_reader
                .doc
                .blocks
                .iter()
                .any(|b| matches!(b, DocBlock::ButtonLink { label, .. } if label == "View details")),
            "CTA button must become ButtonLink: {:?}",
            link_reader.doc.blocks
        );

        // 2. KoRo / BeeFree-style newsletter:
        //    - desktop_hide mobile duplicate MUST be stripped
        //    - width="600" hero (1200x900) MUST compute 600x450
        //    - 2-col product grid with nested presentation tables MUST parse as 2-col Columns with 280x392 images
        //    - bulletproof <a><span style="background-color:#000"> CTA MUST become ButtonLink
        let koro_html = format!(
            r##"
            <img src="{hero_url}" width="600" height="auto" style="width:100%;height:auto">
            <table class="image_block desktop_hide"><tr><td><img src="{prod_url}" width="200"></td></tr></table>
            <table class="row-content" role="presentation"><tbody><tr>
              <td class="column column-1" width="50%">
                <table role="presentation"><tr><td><img src="{prod_url}" width="280" height="auto"></td></tr></table>
                <table role="presentation"><tr><td><p>Festive Box</p></td></tr></table>
                <table role="presentation"><tr><td><a href="https://koro.example/a"><span style="background-color:#000000;border-radius:8px;color:#ffffff;display:inline-block">Jetzt entdecken!</span></a></td></tr></table>
              </td>
              <td class="column column-2" width="50%">
                <table role="presentation"><tr><td><img src="{prod_url}" width="280" height="auto"></td></tr></table>
                <table role="presentation"><tr><td><p>Nut Butter Cups</p></td></tr></table>
                <table role="presentation"><tr><td><a href="https://koro.example/b"><span style="background-color:#000000;border-radius:8px;color:#ffffff;display:inline-block">Jetzt entdecken!</span></a></td></tr></table>
              </td>
            </tr></tbody></table>
            "##
        );
        for mode in [DocMode::Reader, DocMode::Original] {
            let out = parse_email_html(&koro_html, mode, &resolver);
            assert_eq!(out.doc.fallback_note, None);
            assert!(
                out.doc.blocks.iter().any(|b| matches!(
                    b,
                    DocBlock::Image { width: Some(600), height: Some(450), .. }
                )),
                "{mode:?}: hero must be 600x450, got: {:?}",
                out.doc.blocks
            );
            let grid_cols = out.doc.blocks.iter().find_map(|b| match b {
                DocBlock::Columns { cols } if cols.len() == 2 => Some(cols),
                _ => None,
            });
            let cols = grid_cols.unwrap_or_else(|| {
                panic!("{mode:?}: expected 2-column product grid, got: {:?}", out.doc.blocks)
            });
            for col in cols {
                assert!(
                    col.iter().any(|b| matches!(
                        b,
                        DocBlock::Image { width: Some(280), height: Some(392), .. }
                    )),
                    "{mode:?}: product card image must be proportional 280x392 (NOT 280x1600!), got: {col:?}"
                );
                assert!(
                    col.iter()
                        .any(|b| matches!(b, DocBlock::ButtonLink { label, .. } if label == "Jetzt entdecken!")),
                    "{mode:?}: bulletproof CTA span must become ButtonLink, got: {col:?}"
                );
            }
        }
    }

    #[test]
    fn amazon_dispatch_mjml_step_tracker_superscript_price_and_link_cards_parse_cleanly() {
        use superapp_core::ui::Align;
        let mut resolver = ImageResolver::default();
        for (u, w, h) in [
            ("https://m.media-amazon.com/logo.png", 396, 174),
            ("https://m.media-amazon.com/check.png", 54, 54),
            ("https://m.media-amazon.com/prod.jpg", 90, 90),
            ("https://b.stripecdn.com/clock.png", 112, 112),
        ] {
            resolver.remote_cache.insert(url_hash(u), ("/cached".into(), w, h));
        }

        // Amazon-style dispatch: navbar + 1px divider + 4-step tracker (with pixel.gif pending dots)
        // + yellow Track package pill + MJML 25%/75% product row with €14<sup>39</sup> + Total | €13.95
        let amazon_html = r##"
        <table width="100%">
          <tr>
            <td><a href="https://amazon.de"><img src="https://m.media-amazon.com/logo.png" height="36" alt="Amazon"></a></td>
            <td align="right"><table><tr>
              <td><a href="https://amazon.de/orders"><strong>Your Orders</strong></a></td>
              <td><a href="https://amazon.de/account"><strong>Your Account</strong></a></td>
            </tr></table></td>
          </tr>
          <tr><td colspan="2" height="1" style="height:1px;background-color:#D5D9D9;">&nbsp;</td></tr>
        </table>
        <table role="list" width="100%"><tr>
          <td width="25%" role="listitem">
            <div style="border-radius:18px;background:#1196AB;"><img src="https://m.media-amazon.com/check.png" width="19" height="19" alt="Completed"></div>
            <div style="text-align:center;">Ordered</div>
          </td>
          <td width="25%" role="listitem">
            <div style="border-radius:18px;background:#1196AB;"><img src="https://m.media-amazon.com/check.png" width="19" height="19" alt="Completed"></div>
            <div style="text-align:center;font-weight:bold;">Dispatched</div>
          </td>
          <td width="25%" role="listitem">
            <div style="border-radius:18px;background:#E9E7E7;"><img src="https://m.media-amazon.com/etc/pixel.gif" width="19" height="19" alt="Pending"></div>
            <div style="text-align:center;">Out for delivery</div>
          </td>
          <td width="25%" role="listitem">
            <div style="border-radius:18px;background:#E9E7E7;"><img src="https://m.media-amazon.com/etc/pixel.gif" width="19" height="19" alt="Pending"></div>
            <div style="text-align:center;">Delivered</div>
          </td>
        </tr></table>
        <table><tr><td align="center" style="background:#FFD916;">
          <a class="rio-button" href="https://amazon.de/track" style="background:#FFD916;color:#0F1111;border-radius:24px;padding:6px 16px;display:inline-block;">Track package</a>
        </td></tr></table>
        <div>
          <div class="mj-column-per-25" style="display:inline-block;width:25%;">
            <img src="https://m.media-amazon.com/prod.jpg" width="122" alt="Crochet Set">
          </div>
          <div class="mj-column-per-75" style="display:inline-block;width:75%;">
            <div>Crochet Set</div>
            <div><sup>€</sup>14<sup>39</sup></div>
          </div>
        </div>
        <table width="100%"><tr>
          <td align="left" style="width:50%;">Total</td>
          <td align="right" style="width:50%;font-weight:bold;">€13.95</td>
        </tr></table>
        "##;

        let out = parse_email_html(amazon_html, DocMode::Original, &resolver);
        assert!(out.doc.blocks.iter().any(|b| matches!(b, DocBlock::Rule)), "expected 1px navbar divider Rule");
        assert!(
            out.doc.blocks.iter().any(|b| matches!(b, DocBlock::Columns { cols } if cols.len() == 4)),
            "4-step shipment tracker must stay a 4-column horizontal bar, got: {:?}",
            out.doc.blocks
        );
        // Pending dots must be compact empty 18px circles, NOT text pills or full-width banners!
        let tracker = out.doc.blocks.iter().find_map(|b| match b {
            DocBlock::Columns { cols } if cols.len() == 4 => Some(cols),
            _ => None,
        }).unwrap();
        assert!(
            matches!(tracker[2].first(), Some(DocBlock::Card { bg: Some(0xE9E7E7), max_width_px: Some(18), blocks, .. }) if blocks.is_empty()),
            "Pending step must render as compact 18px grey circle dot, got: {:?}",
            tracker[2]
        );
        assert!(
            out.doc.blocks.iter().any(|b| matches!(
                b,
                DocBlock::ButtonLink { label, bg: Some(0xFFD916), full_width: false, align: Align::Left, .. }
                    if label == "Track package"
            )),
            "Amazon Track package button must keep #FFD916 yellow inline pill left-aligned, got: {:?}",
            out.doc.blocks
        );
        let plain = rich_doc_to_plain(&out.doc);
        assert!(plain.contains("€14.39") && !plain.contains("€1439"), "superscript price must read €14.39, got: {plain}");
        assert!(
            out.doc.blocks.iter().any(|b| matches!(b, DocBlock::Columns { cols } if cols.len() == 2 && matches!(cols[0].first(), Some(DocBlock::Image { width: Some(122), .. })))),
            "MJML 25%/75% product row must stay horizontal 2-column, got: {:?}",
            out.doc.blocks
        );
        assert!(
            out.doc.blocks.iter().any(|b| matches!(b, DocBlock::Columns { cols } if cols.len() == 2 && rich_doc_to_plain(&RichDoc { blocks: cols[0].clone(), ..Default::default() }).trim() == "Total")),
            "Total | €13.95 summary row must stay horizontal 2-column, got: {:?}",
            out.doc.blocks
        );

        // Stripe Link: 56px centered icon badge (NOT full-width card!) + #f5f5f5 full-width CTA button
        let link_html = r##"
        <table bgcolor="#ffffff" style="border-radius:24px;">
          <tr><td align="center">
            <table bgcolor="#f5f5f5" align="center" width="56" style="border-radius:32px;">
              <tr><td><img src="https://b.stripecdn.com/clock.png" width="56" height="56" align="center" alt="Activity icon"></td></tr>
            </table>
          </td></tr>
          <tr><td>
            <table class="st-Button st-Button--fullWidth" width="100%">
              <tr><td align="center" class="st-Button-area" style="background-color:#f5f5f5;border-radius:16px;">
                <a role="button" href="https://app.link.com/activity" style="color:#171717;display:block;">View details</a>
              </td></tr>
            </table>
          </td></tr>
        </table>
        "##;
        let lout = parse_email_html(link_html, DocMode::Original, &resolver);
        assert!(
            lout.doc.blocks.iter().any(|b| matches!(
                b,
                DocBlock::Card { max_width_px: Some(56), padding_px: 0, align: Align::Center, .. }
            )),
            "Link 56px clock icon card must stay compact 56px centered, got: {:?}",
            lout.doc.blocks
        );
        assert!(
            lout.doc.blocks.iter().any(|b| matches!(
                b,
                DocBlock::ButtonLink { label, bg: Some(0xF5F5F5), fg: Some(0x171717), full_width: true, .. }
                    if label == "View details"
            )),
            "Link View details button must keep #f5f5f5 full-width style, got: {:?}",
            lout.doc.blocks
        );
    }

    #[test]
    fn original_view_skips_rule_only_empty_painted_cards() {
        let resolver = ImageResolver::default();
        let html = r##"
        <div style="background-color:#202124;padding:16px;"><hr></div>
        <div style="background-color:#202124;padding:16px;"><p style="color:#ffffff">Real content</p></div>
        "##;
        let out = parse_email_html(html, DocMode::Original, &resolver);
        assert!(
            !out.doc.blocks.iter().any(|b| matches!(
                b,
                DocBlock::Card { blocks, max_width_px, .. }
                    if blocks.is_empty() && max_width_px.is_none_or(|w| w > 72)
            )),
            "rule-only painted container must not emit an empty DocBlock::Card: {:?}",
            out.doc.blocks
        );
        assert!(rich_doc_to_plain(&out.doc).contains("Real content"));
    }

    #[test]
    fn rss_base_url_and_inline_media_extraction_work_cleanly() {
        let html = r#"
            <p>Read <a href="./follow-up#part-2">part 2</a> and <a href="javascript:alert(1)">no</a>.</p>
            <p><img src="/img/diagram.png" alt="Diagram"></p>
            <p><video autoplay muted loop controls width="480" height="270" poster="posters/p1.jpg">
                <source src="clips/hover.webm">
                <source src="clips/hover.mp4" type="video/mp4">
            </video></p>
            <p><audio controls src="https://media.example.com/ep1.mp3" type="audio/mpeg"></audio></p>
            <p><video src="http://127.0.0.1/private.mp4"></video></p>
        "#;
        let opts = HtmlOptions {
            base_url: Some("https://grumpy.website/post/123/index.html".into()),
            allow_media: true,
        };
        let out = parse_html_with_options(html, DocMode::Reader, &ImageResolver::default(), &opts);
        // 1. Relative link resolved with fragment preserved; javascript: stripped.
        assert!(out.doc.blocks.iter().any(|b| matches!(
            b,
            DocBlock::Paragraph { spans, .. }
                if spans.iter().any(|s| matches!(
                    s,
                    InlineSpan::Text { link: Some(href), .. }
                        if href == "https://grumpy.website/post/123/follow-up#part-2"
                )) && !spans.iter().any(|s| matches!(
                    s,
                    InlineSpan::Text { link: Some(href), .. } if href.starts_with("javascript:")
                ))
        )));
        // 2. Relative image resolved + queued for remote fetch.
        assert!(out.remote_image_urls.iter().any(|u| u == "https://grumpy.website/img/diagram.png"));
        // 3. Video prefers .mp4 over bare .webm, preserves autoplay/muted/loop & resolves poster.
        assert!(out.doc.blocks.iter().any(|b| matches!(
            b,
            DocBlock::Media {
                kind: superapp_core::ui::MediaKind::Video,
                src_url,
                poster_url: Some(poster),
                width: Some(480),
                height: Some(270),
                autoplay: true,
                muted: true,
                looping: true,
                ..
            } if src_url == "https://grumpy.website/post/123/clips/hover.mp4"
              && poster == "https://grumpy.website/post/123/posters/p1.jpg"
        )));
        assert!(out.remote_image_urls.iter().any(|u| u == "https://grumpy.website/post/123/posters/p1.jpg"));
        // 4. Audio extracted; private loopback video rejected.
        assert!(out.doc.blocks.iter().any(|b| matches!(
            b,
            DocBlock::Media {
                kind: superapp_core::ui::MediaKind::Audio,
                src_url,
                ..
            } if src_url == "https://media.example.com/ep1.mp3"
        )));
        assert!(!out.doc.blocks.iter().any(|b| matches!(
            b,
            DocBlock::Media { src_url, .. } if src_url.contains("127.0.0.1")
        )));
        // 5. Mail default (`allow_media: false`) continues to drop <video>/<audio>.
        let mail_out = parse_email_html(html, DocMode::Reader, &ImageResolver::default());
        assert!(!mail_out.doc.blocks.iter().any(|b| matches!(b, DocBlock::Media { .. })));
    }
}
