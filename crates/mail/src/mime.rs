//! RFC 5322 MIME parsing, rich Reply/Forward draft preparation, standards-compliant
//! `multipart/mixed` -> `multipart/related` -> `multipart/alternative` composition,
//! cross-device server-draft quote splitting, and RFC 6068 `mailto:` URI parsing.

use std::collections::HashSet;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::Utc;
use mail_parser::{Addr, HeaderValue, MessageParser, MimeHeaders};
use percent_encoding::percent_decode_str;
use superapp_core::mail_model::{
    DraftLifecycle, MailAlias, MailDraftRecord, MailInlinePart, MailMessageRecord, MailtoPayload,
    QuotedKind, QuotedRichContent,
};
use superapp_core::ui::{AttachmentChip, DocMode};
use uuid::Uuid;

use crate::html::{
    ImageResolver, extract_cid_refs, html_to_plain_text, normalize_cid, parse_email_html,
    policy::split_bare_urls, sanitize_quoted_html, tree::escape_text,
};

#[derive(Clone, Debug)]
pub struct ParsedAttachment {
    pub part_id: String,
    pub content_id: Option<String>,
    pub filename: String,
    pub mime_type: String,
    pub is_inline: bool,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct ParsedRawMessage {
    pub rfc_message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    pub from_name: String,
    pub from_email: String,
    pub reply_to: Option<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    pub date_ms: i64,
    pub body_plain: String,
    pub body_html: Option<String>,
    pub list_unsubscribe: Option<String>,
    pub list_unsubscribe_post: Option<String>,
    pub attachments: Vec<ParsedAttachment>,
}

fn format_addr(a: &Addr<'_>) -> String {
    match (a.name(), a.address()) {
        (Some(n), Some(e)) if !n.trim().is_empty() => format!("{} <{}>", n.trim(), e.trim()),
        (_, Some(e)) => e.trim().to_string(),
        (Some(n), None) => n.trim().to_string(),
        (None, None) => String::new(),
    }
}

fn collect_addrs(addr: Option<&mail_parser::Address<'_>>) -> Vec<String> {
    let Some(addr) = addr else {
        return Vec::new();
    };
    addr.iter()
        .map(format_addr)
        .filter(|s| !s.is_empty())
        .collect()
}

fn header_string(val: Option<&HeaderValue<'_>>) -> Option<String> {
    match val? {
        HeaderValue::Text(t) => Some(t.trim().to_string()).filter(|s| !s.is_empty()),
        HeaderValue::TextList(list) => {
            let joined = list
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            (!joined.is_empty()).then_some(joined)
        }
        HeaderValue::Address(a) => {
            let joined = collect_addrs(Some(a)).join(", ");
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

/// Parses raw RFC 5322 email bytes into structured headers, text/HTML bodies, and parts.
pub fn parse_raw_message(raw: &[u8]) -> Option<ParsedRawMessage> {
    let msg = MessageParser::default().parse(raw)?;
    let (from_name, from_email) = msg
        .from()
        .and_then(|a| a.first())
        .map(|a| {
            let email = a.address().unwrap_or("").trim().to_string();
            let name = a
                .name()
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| email.clone());
            (name, email)
        })
        .unwrap_or_else(|| ("Unknown".into(), String::new()));

    let reply_to = msg
        .reply_to()
        .and_then(|a| a.first())
        .and_then(|a| a.address())
        .map(|e| e.trim().to_string())
        .filter(|s| !s.is_empty());

    let to = collect_addrs(msg.to());
    let cc = collect_addrs(msg.cc());
    let subject = msg.subject().unwrap_or("(no subject)").trim().to_string();
    let date_ms = msg
        .date()
        .map(|d| d.to_timestamp() * 1000)
        .unwrap_or_else(|| Utc::now().timestamp_millis());

    let rfc_message_id = msg
        .message_id()
        .map(|id| format!("<{}>", id.trim_matches(&['<', '>'][..])));
    let normalize_id_list = |raw: Option<String>| -> Option<String> {
        let joined = raw?
            .split_whitespace()
            .filter_map(|tok| {
                let inner = tok.trim_matches(&['<', '>', ','][..]);
                (!inner.is_empty()).then(|| format!("<{inner}>"))
            })
            .collect::<Vec<_>>()
            .join(" ");
        (!joined.is_empty()).then_some(joined)
    };
    let in_reply_to = normalize_id_list(header_string(Some(msg.in_reply_to())));
    let references = normalize_id_list(header_string(Some(msg.references())));

    let list_unsubscribe = msg
        .headers()
        .iter()
        .find(|h| h.name.as_str().eq_ignore_ascii_case("list-unsubscribe"))
        .and_then(|h| header_string(Some(&h.value)));
    let list_unsubscribe_post = msg
        .headers()
        .iter()
        .find(|h| h.name.as_str().eq_ignore_ascii_case("list-unsubscribe-post"))
        .and_then(|h| header_string(Some(&h.value)));

    let body_html = msg.body_html(0).map(|h| h.into_owned());
    let body_plain = msg
        .body_text(0)
        .map(|t| t.into_owned())
        .or_else(|| body_html.as_deref().map(html_to_plain_text))
        .unwrap_or_default();

    let mut attachments = Vec::new();
    let html_lower = body_html.as_deref().unwrap_or("").to_ascii_lowercase();
    for (idx, part) in msg.attachments().enumerate() {
        let raw_cid = part
            .content_id()
            .map(|c| c.trim().trim_matches(&['<', '>'][..]).to_string())
            .filter(|s| !s.is_empty());
        let cid_referenced = raw_cid.as_deref().is_some_and(|c| {
            html_lower.contains(&format!("cid:{}", c.to_ascii_lowercase()))
        });
        let disp_inline = part
            .content_disposition()
            .is_some_and(|d| d.c_type.eq_ignore_ascii_case("inline"));
        let disp_attachment = part
            .content_disposition()
            .is_some_and(|d| d.c_type.eq_ignore_ascii_case("attachment"));
        let is_inline = (disp_inline && !disp_attachment) || cid_referenced;
        let content_id = raw_cid;
        let mime_type = part
            .content_type()
            .map(|ct| match &ct.c_subtype {
                Some(sub) => format!("{}/{}", ct.c_type, sub),
                None => ct.c_type.to_string(),
            })
            .unwrap_or_else(|| "application/octet-stream".into());
        let filename = part
            .attachment_name()
            .map(|n| n.to_string())
            .or_else(|| content_id.as_ref().map(|c| format!("inline-{c}")))
            .unwrap_or_else(|| format!("attachment-{}", idx + 1));
        attachments.push(ParsedAttachment {
            part_id: format!("part-{idx}"),
            content_id,
            filename,
            mime_type,
            is_inline,
            data: part.contents().to_vec(),
        });
    }

    Some(ParsedRawMessage {
        rfc_message_id,
        in_reply_to,
        references,
        from_name,
        from_email,
        reply_to,
        to,
        cc,
        subject,
        date_ms,
        body_plain,
        body_html,
        list_unsubscribe,
        list_unsubscribe_post,
        attachments,
    })
}

/// Extracts bare lowercase email address from `"Name <addr@example.com>"` or `"addr@example.com"`.
pub fn extract_email_addr(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(start) = trimmed.rfind('<')
        && let Some(end) = trimmed[start + 1..].find('>')
    {
        return trimmed[start + 1..start + 1 + end].trim().to_ascii_lowercase();
    }
    trimmed.to_ascii_lowercase()
}

/// Splits a comma/semicolon-separated recipient string cleanly (respecting quoted display names).
pub fn split_address_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in raw.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(ch);
            }
            ',' | ';' if !in_quotes => {
                let s = cur.trim();
                if !s.is_empty() {
                    out.push(s.to_string());
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    let s = cur.trim();
    if !s.is_empty() {
        out.push(s.to_string());
    }
    out
}

/// Normalizes `Re:` / `Fwd:` prefixes without stacking (`Re: Re: Foo` -> `Re: Foo`).
pub fn prefixed_subject(prefix: &str, subject: &str) -> String {
    let mut s = subject.trim();
    loop {
        let lower = s.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("re:") {
            let offset = s.len() - rest.len();
            s = s[offset..].trim();
        } else if let Some(rest) = lower.strip_prefix("fwd:") {
            let offset = s.len() - rest.len();
            s = s[offset..].trim();
        } else if let Some(rest) = lower.strip_prefix("fw:") {
            let offset = s.len() - rest.len();
            s = s[offset..].trim();
        } else {
            break;
        }
    }
    if s.is_empty() {
        prefix.trim().to_string()
    } else {
        format!("{} {}", prefix.trim(), s)
    }
}

/// Selects the best `From` alias matching `To:` first, then `Cc:`, falling back to account default.
pub fn choose_reply_alias<'a>(
    original: &MailMessageRecord,
    aliases: &'a [MailAlias],
) -> Option<&'a MailAlias> {
    let to_emails: HashSet<String> = original
        .to
        .iter()
        .map(|s| extract_email_addr(s))
        .collect();
    if let Some(matched) = aliases
        .iter()
        .find(|a| to_emails.contains(&a.email.to_ascii_lowercase()))
    {
        return Some(matched);
    }
    let cc_emails: HashSet<String> = original
        .cc
        .iter()
        .map(|s| extract_email_addr(s))
        .collect();
    if let Some(matched) = aliases
        .iter()
        .find(|a| cc_emails.contains(&a.email.to_ascii_lowercase()))
    {
        return Some(matched);
    }
    aliases
        .iter()
        .find(|a| a.account_id == original.account_id && a.is_default)
        .or_else(|| aliases.iter().find(|a| a.account_id == original.account_id))
        .or_else(|| aliases.iter().find(|a| a.is_default))
        .or_else(|| aliases.first())
}

/// Builds a rich Reply or Reply-All draft preserving original HTML & referenced `cid:` inline parts.
pub fn prepare_reply_draft(
    original: &MailMessageRecord,
    original_html_raw: Option<&str>,
    thread_subject: &str,
    remote_thread_id: Option<String>,
    reply_all: bool,
    aliases: &[MailAlias],
    resolver: &ImageResolver,
) -> MailDraftRecord {
    let chosen = choose_reply_alias(original, aliases);
    let own_emails: HashSet<String> = aliases
        .iter()
        .map(|a| a.email.to_ascii_lowercase())
        .collect();

    let primary_target = original
        .reply_to
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&original.from_email)
        .trim()
        .to_string();

    let mut to_list = Vec::new();
    let mut seen = HashSet::new();
    if !primary_target.is_empty() {
        seen.insert(extract_email_addr(&primary_target));
        to_list.push(primary_target);
    }

    let mut cc_list = Vec::new();
    if reply_all {
        for addr in original.to.iter().chain(original.cc.iter()) {
            let email = extract_email_addr(addr);
            if !email.is_empty() && !own_emails.contains(&email) && seen.insert(email) {
                cc_list.push(addr.clone());
            }
        }
    }

    let in_reply_to = original.rfc_message_id.clone();
    let references = match (&original.references, &original.rfc_message_id) {
        (Some(refs), Some(mid)) if !refs.contains(mid.as_str()) => Some(format!("{refs} {mid}")),
        (Some(refs), _) => Some(refs.clone()),
        (None, Some(mid)) => Some(mid.clone()),
        (None, None) => None,
    };

    let header = format!(
        "On {}, {} <{}> wrote:",
        original.date_label, original.from_name, original.from_email
    );
    let quoted_plain = original
        .body_plain
        .lines()
        .map(|l| format!("> {l}"))
        .collect::<Vec<_>>()
        .join("\n");

    let sanitized_html = original_html_raw
        .filter(|h| crate::html::looks_like_html(h) || h.trim() != original.body_plain.trim())
        .map(sanitize_quoted_html)
        .filter(|h| !h.trim().is_empty());
    let inline_parts = filter_referenced_inline_parts(
        sanitized_html.as_deref(),
        &original.inline_parts,
    );
    let preview_doc = sanitized_html
        .as_deref()
        .map(|h| parse_email_html(h, DocMode::Original, resolver).doc)
        .or_else(|| original.original_doc.clone().or_else(|| original.reader_doc.clone()));

    MailDraftRecord {
        id: format!("draft-{}", Uuid::new_v4().simple()),
        account_id: chosen
            .map(|a| a.account_id.clone())
            .unwrap_or_else(|| original.account_id.clone()),
        alias_id: chosen.map(|a| a.id.clone()).unwrap_or_default(),
        from_address: chosen.map(|a| a.email.clone()).unwrap_or_default(),
        from_name: chosen.map(|a| a.display_name.clone()).unwrap_or_default(),
        remote_draft_id: None,
        remote_thread_id,
        thread_id: Some(original.thread_id.clone()),
        in_reply_to,
        references,
        to: to_list.join(", "),
        cc: cc_list.join(", "),
        subject: prefixed_subject("Re:", thread_subject),
        body_plain: String::new(),
        quoted: QuotedRichContent {
            kind: QuotedKind::Reply,
            header,
            plain: quoted_plain,
            html: sanitized_html,
            preview_doc,
            inline_parts,
            source_message_id: Some(original.id.clone()),
        },
        include_quoted: true,
        attachments: Vec::new(),
        forwarding_attachments_pending: false,
        lifecycle: DraftLifecycle::Editing,
        send_after_ms: None,
        last_error: None,
    }
}

/// Builds a rich Forward draft preserving original sanitized HTML, inline `cid:` parts,
/// and original file attachments (flagged `forwarding_attachments_pending` if any aren't downloaded yet).
pub fn prepare_forward_draft(
    original: &MailMessageRecord,
    original_html_raw: Option<&str>,
    thread_subject: &str,
    aliases: &[MailAlias],
    resolver: &ImageResolver,
) -> MailDraftRecord {
    let chosen = choose_reply_alias(original, aliases);
    let cc_line = if original.cc.is_empty() {
        String::new()
    } else {
        format!("\nCc: {}", original.cc.join(", "))
    };
    let header = format!(
        "---------- Forwarded message ----------\nFrom: {} <{}>\nDate: {}\nSubject: {}\nTo: {}{}",
        original.from_name,
        original.from_email,
        original.date_label,
        thread_subject,
        original.to.join(", "),
        cc_line,
    );
    let sanitized_html = original_html_raw
        .filter(|h| crate::html::looks_like_html(h) || h.trim() != original.body_plain.trim())
        .map(sanitize_quoted_html)
        .filter(|h| !h.trim().is_empty());
    let inline_parts = filter_referenced_inline_parts(
        sanitized_html.as_deref(),
        &original.inline_parts,
    );
    let preview_doc = sanitized_html
        .as_deref()
        .map(|h| parse_email_html(h, DocMode::Original, resolver).doc)
        .or_else(|| original.original_doc.clone().or_else(|| original.reader_doc.clone()));

    let forwarded_attachments: Vec<AttachmentChip> = original
        .attachments
        .iter()
        .cloned()
        .map(|mut a| {
            a.removable = true;
            a
        })
        .collect();
    let pending = forwarded_attachments
        .iter()
        .any(|a| !a.downloaded || a.local_path.is_none());

    MailDraftRecord {
        id: format!("draft-{}", Uuid::new_v4().simple()),
        account_id: chosen
            .map(|a| a.account_id.clone())
            .unwrap_or_else(|| original.account_id.clone()),
        alias_id: chosen.map(|a| a.id.clone()).unwrap_or_default(),
        from_address: chosen.map(|a| a.email.clone()).unwrap_or_default(),
        from_name: chosen.map(|a| a.display_name.clone()).unwrap_or_default(),
        remote_draft_id: None,
        remote_thread_id: None,
        thread_id: None,
        in_reply_to: None,
        references: None,
        to: String::new(),
        cc: String::new(),
        subject: prefixed_subject("Fwd:", thread_subject),
        body_plain: String::new(),
        quoted: QuotedRichContent {
            kind: QuotedKind::Forward,
            header,
            plain: original.body_plain.clone(),
            html: sanitized_html,
            preview_doc,
            inline_parts,
            source_message_id: Some(original.id.clone()),
        },
        include_quoted: true,
        attachments: forwarded_attachments,
        forwarding_attachments_pending: pending,
        lifecycle: DraftLifecycle::Editing,
        send_after_ms: None,
        last_error: None,
    }
}

fn filter_referenced_inline_parts(
    html: Option<&str>,
    all_parts: &[MailInlinePart],
) -> Vec<MailInlinePart> {
    let Some(html) = html else {
        return Vec::new();
    };
    let referenced: HashSet<String> = extract_cid_refs(html).into_iter().collect();
    all_parts
        .iter()
        .filter(|p| referenced.contains(&normalize_cid(&p.content_id)))
        .cloned()
        .collect()
}

/// Converts typed plain-text paragraphs into clean HTML with auto-linked public URLs.
pub fn plain_text_to_reply_html(plain: &str) -> String {
    let normalized = plain.replace("\r\n", "\n").replace('\r', "\n");
    if normalized.trim().is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for para in normalized.split("\n\n") {
        out.push_str("<div>");
        for (i, line) in para.split('\n').enumerate() {
            if i > 0 {
                out.push_str("<br>");
            }
            for (seg, href) in split_bare_urls(line) {
                if let Some(url) = href {
                    out.push_str(&format!(
                        "<a href=\"{}\">{}</a>",
                        crate::html::tree::escape_attr(&url),
                        escape_text(&seg)
                    ));
                } else {
                    out.push_str(&escape_text(&seg));
                }
            }
        }
        out.push_str("</div>");
    }
    out
}

/// Composes the final `(plain_body, Option<html_body>)` pair for a draft (shared by both RFC 5322 MIME and JMAP).
pub fn compose_body_parts(draft: &MailDraftRecord) -> (String, Option<String>) {
    let typed = draft.body_plain.replace("\r\n", "\n").replace('\r', "\n");
    if !draft.has_rich_quote() {
        return (typed, None);
    }
    let sep = if typed.trim().is_empty() { "" } else { "\n\n" };
    let plain = format!(
        "{}{}{}\n{}",
        typed.trim_end(),
        sep,
        draft.quoted.header,
        draft.quoted.plain
    );

    let html = draft.quoted.html.as_deref().map(|quoted_html| {
        let user_html = plain_text_to_reply_html(&typed);
        let attr_html = escape_text(&draft.quoted.header).replace('\n', "<br>");
        let kind_attr = match draft.quoted.kind {
            QuotedKind::Forward => "forward",
            QuotedKind::Reply | QuotedKind::None => "reply",
        };
        let wrapped_quote = match draft.quoted.kind {
            QuotedKind::Forward => format!(
                "<div class=\"gmail_quote\" data-superapp-quote=\"{kind_attr}\">\
                 <div class=\"gmail_attr\" data-superapp-attr=\"1\" style=\"color:#555;margin-bottom:8px\">{attr_html}</div>\
                 <div data-superapp-quote-body=\"1\">{quoted_html}</div></div>"
            ),
            QuotedKind::Reply | QuotedKind::None => format!(
                "<div class=\"gmail_quote\" data-superapp-quote=\"{kind_attr}\">\
                 <div class=\"gmail_attr\" data-superapp-attr=\"1\" style=\"color:#555;margin-bottom:6px\">{attr_html}</div>\
                 <blockquote class=\"gmail_quote\" data-superapp-quote-body=\"1\" style=\"margin:0 0 0 .8ex;border-left:1px #ccc solid;padding-left:1ex\">{quoted_html}</blockquote></div>"
            ),
        };
        format!(
            "<!doctype html><html><body style=\"font-family:-apple-system,BlinkMacSystemFont,sans-serif;font-size:14px;color:#111111;line-height:1.5\">\
             <div data-superapp-reply=\"1\">{user_html}</div><br>{wrapped_quote}</body></html>"
        )
    });

    (plain, html)
}

fn extract_superapp_quote_parts(quote_section: &str, default_header: &str) -> (String, String) {
    let header = if let Some(attr_pos) = quote_section.find("data-superapp-attr=\"1\"")
        && let Some(gt) = quote_section[attr_pos..].find('>')
    {
        let start = attr_pos + gt + 1;
        if let Some(end_div) = quote_section[start..].find("</div>") {
            let raw_attr = &quote_section[start..start + end_div];
            let with_nl = raw_attr
                .replace("<br>", "\n")
                .replace("<br/>", "\n")
                .replace("<br />", "\n");
            let plain_h = html_to_plain_text(&with_nl);
            if !plain_h.trim().is_empty() {
                plain_h
            } else {
                default_header.to_string()
            }
        } else {
            default_header.to_string()
        }
    } else {
        default_header.to_string()
    };

    if let Some(body_pos) = quote_section.find("data-superapp-quote-body=\"1\"")
        && let Some(gt) = quote_section[body_pos..].find('>')
    {
        let inner_start = body_pos + gt + 1;
        let mut inner = quote_section[inner_start..].trim_end();
        // Strip trailing `</body></html>` + closing wrapper tags cleanly (outermost first).
        for suffix in [
            "</html>",
            "</body>",
            "</div>",
            "</blockquote>",
            "</div>",
        ] {
            let trimmed = inner.trim_end();
            if let Some(stripped) = trimmed
                .len()
                .checked_sub(suffix.len())
                .filter(|&i| trimmed[i..].eq_ignore_ascii_case(suffix))
                .map(|i| &trimmed[..i])
            {
                inner = stripped;
            }
        }
        return (header, inner.to_string());
    }

    (header, quote_section.to_string())
}

/// Splits a synced server draft (Gmail / Fastmail) back into editable plain text + preserved rich quote
/// so resuming a rich reply/forward across macOS and Galaxy Fold 8 never flattens or re-nests the quoted HTML!
pub fn split_draft_quote(
    html: Option<&str>,
    plain: &str,
    inline_parts: &[MailInlinePart],
    resolver: &ImageResolver,
) -> (String, QuotedRichContent) {
    if let Some(raw_html) = html
        && let Some(idx) = raw_html
            .find("data-superapp-quote=\"")
            .or_else(|| raw_html.find("class=\"gmail_quote\""))
    {
        // Walk back to the opening `<div` of the quote marker.
        if let Some(div_start) = raw_html[..idx].rfind("<div") {
            let before_html = &raw_html[..div_start];
            let quote_section = &raw_html[div_start..];
            let kind = if quote_section.contains("data-superapp-quote=\"forward\"")
                || quote_section.contains("Forwarded message")
            {
                QuotedKind::Forward
            } else {
                QuotedKind::Reply
            };
            let default_header = if kind == QuotedKind::Forward {
                "---------- Forwarded message ----------"
            } else {
                "Quoted message:"
            };
            let (header, inner_quote_html) =
                extract_superapp_quote_parts(quote_section, default_header);
            let editable = html_to_plain_text(before_html);
            let sanitized = sanitize_quoted_html(&inner_quote_html);
            let quoted_plain = html_to_plain_text(&sanitized);
            let preview_doc = Some(parse_email_html(&sanitized, DocMode::Original, resolver).doc);
            let kept_inline = filter_referenced_inline_parts(Some(&sanitized), inline_parts);
            return (
                editable,
                QuotedRichContent {
                    kind,
                    header,
                    plain: quoted_plain,
                    html: Some(sanitized),
                    preview_doc,
                    inline_parts: kept_inline,
                    source_message_id: None,
                },
            );
        }
    }
    (plain.to_string(), QuotedRichContent::default())
}

/// Encodes non-ASCII header text via RFC 2047 UTF-8 Base64 words.
pub fn encode_rfc2047(s: &str) -> String {
    let clean: String = s.chars().filter(|&c| c != '\r' && c != '\n').collect();
    if clean.is_ascii() {
        clean
    } else {
        format!("=?UTF-8?B?{}?=", STANDARD.encode(clean.as_bytes()))
    }
}

fn wrap_base64_76(bytes: &[u8]) -> String {
    let raw = STANDARD.encode(bytes);
    let mut out = String::with_capacity(raw.len() + raw.len() / 38);
    for (i, chunk) in raw.as_bytes().chunks(76).enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
    }
    out
}

/// Binary attachment or inline part payload ready for RFC 5322 serialization.
#[derive(Clone, Debug)]
pub struct MimeBinaryPart {
    pub filename: String,
    pub mime_type: String,
    pub content_id: Option<String>,
    pub bytes: Vec<u8>,
}

/// Builds a complete RFC 5322 MIME message (for Gmail `raw` base64url drafts/sends and local tests).
pub fn build_rfc5322_message(
    draft: &MailDraftRecord,
    inline_parts: &[MimeBinaryPart],
    file_attachments: &[MimeBinaryPart],
) -> Vec<u8> {
    let mut lines: Vec<String> = Vec::new();

    if !draft.from_address.trim().is_empty() {
        let from_hdr = if draft.from_name.trim().is_empty() {
            draft.from_address.trim().to_string()
        } else {
            let display = format_rfc5322_display_name(draft.from_name.trim());
            format!("{display} <{}>", draft.from_address.trim())
        };
        lines.push(format!("From: {from_hdr}"));
    }
    if !draft.to.trim().is_empty() {
        lines.push(format!("To: {}", sanitize_header_line(&draft.to)));
    }
    if !draft.cc.trim().is_empty() {
        lines.push(format!("Cc: {}", sanitize_header_line(&draft.cc)));
    }
    lines.push(format!("Subject: {}", encode_rfc2047(&draft.subject)));
    if let Some(irt) = draft.in_reply_to.as_deref().filter(|s| !s.trim().is_empty()) {
        lines.push(format!("In-Reply-To: {}", sanitize_header_line(irt)));
    }
    if let Some(refs) = draft.references.as_deref().filter(|s| !s.trim().is_empty()) {
        let folded = fold_header_tokens(&sanitize_header_line(refs), 72);
        lines.push(format!("References: {folded}"));
    }
    let host = draft
        .from_address
        .split('@')
        .nth(1)
        .filter(|h| !h.is_empty())
        .unwrap_or("superapp.local");
    lines.push(format!("Date: {}", Utc::now().to_rfc2822()));
    lines.push(format!("Message-ID: <{}@{}>", Uuid::new_v4().simple(), host));
    lines.push("MIME-Version: 1.0".into());

    let (plain_body, html_body) = compose_body_parts(draft);
    let b_mixed = format!("mix_{}", Uuid::new_v4().simple());
    let b_rel = format!("rel_{}", Uuid::new_v4().simple());
    let b_alt = format!("alt_{}", Uuid::new_v4().simple());

    let write_body = |dst: &mut Vec<String>| {
        let write_alt = |inner: &mut Vec<String>| {
            if let Some(html) = &html_body {
                inner.push(format!(
                    "Content-Type: multipart/alternative; boundary=\"{b_alt}\""
                ));
                inner.push(String::new());
                inner.push(format!("--{b_alt}"));
                inner.push("Content-Type: text/plain; charset=UTF-8".into());
                inner.push("Content-Transfer-Encoding: base64".into());
                inner.push(String::new());
                inner.push(wrap_base64_76(plain_body.as_bytes()));
                inner.push(format!("--{b_alt}"));
                inner.push("Content-Type: text/html; charset=UTF-8".into());
                inner.push("Content-Transfer-Encoding: base64".into());
                inner.push(String::new());
                inner.push(wrap_base64_76(html.as_bytes()));
                inner.push(format!("--{b_alt}--"));
            } else {
                inner.push("Content-Type: text/plain; charset=UTF-8".into());
                inner.push("Content-Transfer-Encoding: base64".into());
                inner.push(String::new());
                inner.push(wrap_base64_76(plain_body.as_bytes()));
            }
        };

        if html_body.is_some() && !inline_parts.is_empty() {
            dst.push(format!(
                "Content-Type: multipart/related; boundary=\"{b_rel}\"; type=\"multipart/alternative\""
            ));
            dst.push(String::new());
            dst.push(format!("--{b_rel}"));
            write_alt(dst);
            for part in inline_parts {
                // Preserve exact-case Content-ID (strip only outer `<...>` and `cid:`).
                let cid = part
                    .content_id
                    .as_deref()
                    .map(|c| {
                        let t = c.trim();
                        let t = if t.len() >= 4 && t[..4].eq_ignore_ascii_case("cid:") {
                            &t[4..]
                        } else {
                            t
                        };
                        t.trim_matches(&['<', '>'][..]).to_string()
                    })
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
                dst.push(format!("--{b_rel}"));
                dst.push(format!(
                    "Content-Type: {}",
                    sanitize_header_line(&part.mime_type)
                ));
                dst.push("Content-Transfer-Encoding: base64".into());
                dst.push(format!("Content-ID: <{cid}>"));
                dst.push("Content-Disposition: inline".into());
                dst.push(String::new());
                dst.push(wrap_base64_76(&part.bytes));
            }
            dst.push(format!("--{b_rel}--"));
        } else {
            write_alt(dst);
        }
    };

    if !file_attachments.is_empty() {
        lines.push(format!(
            "Content-Type: multipart/mixed; boundary=\"{b_mixed}\""
        ));
        lines.push(String::new());
        lines.push(format!("--{b_mixed}"));
        write_body(&mut lines);
        for file in file_attachments {
            let safe_name = encode_rfc2047(&file.filename).replace('"', "'");
            lines.push(format!("--{b_mixed}"));
            lines.push(format!(
                "Content-Type: {}; name=\"{}\"",
                sanitize_header_line(&file.mime_type),
                safe_name
            ));
            lines.push("Content-Transfer-Encoding: base64".into());
            lines.push(format!(
                "Content-Disposition: attachment; filename=\"{}\"",
                safe_name
            ));
            lines.push(String::new());
            lines.push(wrap_base64_76(&file.bytes));
        }
        lines.push(format!("--{b_mixed}--"));
    } else {
        write_body(&mut lines);
    }

    let mut out = lines.join("\r\n");
    out.push_str("\r\n");
    out.into_bytes()
}

fn format_rfc5322_display_name(name: &str) -> String {
    let clean = sanitize_header_line(name);
    if !clean.is_ascii() {
        return encode_rfc2047(&clean);
    }
    let needs_quotes = clean
        .chars()
        .any(|c| matches!(c, ',' | '"' | '\\' | '(' | ')' | '<' | '>' | '@' | ';' | ':' | '.' | '[' | ']'));
    if needs_quotes {
        let escaped = clean.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        clean
    }
}

fn fold_header_tokens(raw: &str, max_col: usize) -> String {
    let mut out = String::new();
    let mut line_len = 0usize;
    for tok in raw.split_whitespace() {
        if !out.is_empty() {
            if line_len + 1 + tok.len() > max_col {
                out.push_str("\r\n ");
                line_len = 1;
            } else {
                out.push(' ');
                line_len += 1;
            }
        }
        out.push_str(tok);
        line_len += tok.len();
    }
    out
}

fn sanitize_header_line(s: &str) -> String {
    s.chars()
        .filter(|&c| c != '\r' && c != '\n')
        .collect::<String>()
        .trim()
        .to_string()
}

/// Parses an RFC 6068 `mailto:` URI into a structured `MailtoPayload` (case-insensitive scheme).
pub fn parse_mailto_uri(raw: &str) -> Option<MailtoPayload> {
    let trimmed = raw.trim();
    if trimmed.len() < 7 || !trimmed[..7].eq_ignore_ascii_case("mailto:") {
        return None;
    }
    let rest = &trimmed[7..];
    let (to_part, query_part) = match rest.split_once('?') {
        Some((t, q)) => (t, Some(q)),
        None => (rest, None),
    };
    let mut payload = MailtoPayload {
        to: decode_mailto_component(to_part),
        cc: String::new(),
        subject: String::new(),
        body: String::new(),
    };
    if let Some(q) = query_part {
        for pair in q.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            let decoded = decode_mailto_component(v);
            match k.trim().to_ascii_lowercase().as_str() {
                "to" => {
                    if payload.to.is_empty() {
                        payload.to = decoded;
                    } else if !decoded.is_empty() {
                        payload.to.push_str(", ");
                        payload.to.push_str(&decoded);
                    }
                }
                "cc" => payload.cc = decoded,
                "subject" => payload.subject = decoded,
                "body" => payload.body = decoded,
                _ => {}
            }
        }
    }
    Some(payload)
}

fn decode_mailto_component(raw: &str) -> String {
    percent_decode_str(raw).decode_utf8_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_aliases() -> Vec<MailAlias> {
        vec![
            MailAlias {
                id: "al-1".into(),
                account_id: "acc-1".into(),
                remote_id: "id-1".into(),
                email: "me@fastmail.com".into(),
                display_name: "Andrey".into(),
                is_default: true,
            },
            MailAlias {
                id: "al-2".into(),
                account_id: "acc-1".into(),
                remote_id: "id-2".into(),
                email: "work@domain.com".into(),
                display_name: "Andrey Work".into(),
                is_default: false,
            },
        ]
    }

    fn sample_rich_message() -> (MailMessageRecord, String) {
        let html = r#"<html><body><p>Invoice <b>#42</b></p><img src="cid:logo@inv"><script>bad()</script></body></html>"#.to_string();
        let msg = MailMessageRecord {
            id: "m1".into(),
            thread_id: "t1".into(),
            account_id: "acc-1".into(),
            remote_message_id: "rm1".into(),
            rfc_message_id: Some("<orig-1@billing.example>".into()),
            in_reply_to: None,
            references: None,
            from_name: "Billing".into(),
            from_email: "billing@example.com".into(),
            reply_to: None,
            to: vec!["work@domain.com".into(), "colleague@example.com".into()],
            cc: vec!["me@fastmail.com".into(), "finance@example.com".into()],
            date_ms: 1_700_000_000_000,
            date_label: "Dec 3, 2026".into(),
            unread: false,
            starred: false,
            is_draft: false,
            body_plain: "Invoice #42".into(),
            has_html: true,
            reader_doc: None,
            original_doc: None,
            attachments: vec![AttachmentChip {
                id: "att-1".into(),
                filename: "invoice-42.pdf".into(),
                mime_type: "application/pdf".into(),
                size_bytes: 12_345,
                downloaded: true,
                local_path: Some("/tmp/invoice-42.pdf".into()),
                removable: false,
            }],
            inline_parts: vec![
                MailInlinePart {
                    content_id: "logo@inv".into(),
                    mime_type: "image/png".into(),
                    local_path: "/tmp/logo.png".into(),
                },
                MailInlinePart {
                    content_id: "unused@inv".into(),
                    mime_type: "image/png".into(),
                    local_path: "/tmp/unused.png".into(),
                },
            ],
            list_unsubscribe: None,
            list_unsubscribe_post: None,
        };
        (msg, html)
    }

    #[test]
    fn reply_all_picks_matching_alias_excludes_self_and_preserves_rich_mime_and_roundtrips_draft() {
        let (msg, html) = sample_rich_message();
        let aliases = sample_aliases();
        let mut draft = prepare_reply_draft(
            &msg,
            Some(&html),
            "Re: Invoice #42",
            Some("rthr-1".into()),
            true,
            &aliases,
            &ImageResolver::default(),
        );
        assert_eq!(draft.from_address, "work@domain.com");
        assert_eq!(draft.subject, "Re: Invoice #42");
        assert_eq!(draft.to, "billing@example.com");
        assert!(draft.cc.contains("colleague@example.com"));
        assert!(draft.cc.contains("finance@example.com"));
        assert!(!draft.cc.contains("me@fastmail.com"));
        assert!(!draft.cc.contains("work@domain.com"));
        assert_eq!(draft.quoted.inline_parts.len(), 1);
        assert_eq!(draft.quoted.inline_parts[0].content_id, "logo@inv");

        draft.body_plain = "Paid! See https://example.com/receipt".into();
        let raw = build_rfc5322_message(
            &draft,
            &[MimeBinaryPart {
                filename: "logo.png".into(),
                mime_type: "image/png".into(),
                content_id: Some("logo@inv".into()),
                bytes: b"\x89PNG\r\n\x1a\n1234".to_vec(),
            }],
            &[],
        );

        let parsed = parse_raw_message(&raw).expect("valid RFC5322 reply");
        assert_eq!(parsed.in_reply_to.as_deref(), Some("<orig-1@billing.example>"));
        assert!(parsed.body_plain.contains("Paid! See https://example.com/receipt"));
        assert!(parsed.body_plain.contains("> Invoice #42"));
        let parsed_html = parsed.body_html.expect("multipart/alternative HTML part");
        assert!(parsed_html.contains("data-superapp-quote=\"reply\""));
        assert!(parsed_html.contains("cid:logo@inv"));
        assert!(!parsed_html.contains("<script>"));
        assert_eq!(parsed.attachments.len(), 1);
        assert!(parsed.attachments[0].is_inline);

        // Cross-device server draft round-trip splits editable text from preserved rich quote!
        let (re_body, re_quoted) = split_draft_quote(
            Some(&parsed_html),
            &parsed.body_plain,
            &draft.quoted.inline_parts,
            &ImageResolver::default(),
        );
        assert!(re_body.contains("Paid!"), "re_body={re_body}");
        assert_eq!(re_quoted.kind, QuotedKind::Reply);
        assert!(re_quoted.html.as_deref().unwrap().contains("cid:logo@inv"));
    }

    #[test]
    fn forward_preserves_rich_html_inline_cid_and_original_attachments() {
        let (msg, html) = sample_rich_message();
        let draft = prepare_forward_draft(
            &msg,
            Some(&html),
            "Fwd: Invoice #42",
            &sample_aliases(),
            &ImageResolver::default(),
        );
        assert_eq!(draft.subject, "Fwd: Invoice #42");
        assert_eq!(draft.quoted.kind, QuotedKind::Forward);
        assert_eq!(draft.attachments.len(), 1);
        assert_eq!(draft.attachments[0].filename, "invoice-42.pdf");
        assert!(draft.attachments[0].removable);
        assert!(!draft.forwarding_attachments_pending);

        let raw = build_rfc5322_message(
            &draft,
            &[MimeBinaryPart {
                filename: "logo.png".into(),
                mime_type: "image/png".into(),
                content_id: Some("logo@inv".into()),
                bytes: b"\x89PNG\r\n\x1a\n1234".to_vec(),
            }],
            &[MimeBinaryPart {
                filename: "invoice-42.pdf".into(),
                mime_type: "application/pdf".into(),
                content_id: None,
                bytes: b"%PDF-1.4".to_vec(),
            }],
        );
        let parsed = parse_raw_message(&raw).expect("valid RFC5322 forward");
        assert_eq!(parsed.attachments.len(), 2);
        assert!(parsed.attachments.iter().any(|a| a.is_inline && a.content_id.as_deref() == Some("logo@inv")));
        assert!(parsed.attachments.iter().any(|a| !a.is_inline && a.filename == "invoice-42.pdf"));
    }

    #[test]
    fn mailto_parser_decodes_rfc6068_fields() {
        let p = parse_mailto_uri(
            "mailto:alice@example.com?cc=bob%40example.com&subject=Hello%20World&body=Line%201%0ALine%202",
        )
        .unwrap();
        assert_eq!(p.to, "alice@example.com");
        assert_eq!(p.cc, "bob@example.com");
        assert_eq!(p.subject, "Hello World");
        assert_eq!(p.body, "Line 1\nLine 2");

        // Case-insensitive scheme handling
        let upper = parse_mailto_uri("MAILTO:carol@example.com?Subject=Caps").unwrap();
        assert_eq!(upper.to, "carol@example.com");
        assert_eq!(upper.subject, "Caps");
    }

    #[test]
    fn repeated_server_draft_roundtrip_never_renests_quotes() {
        let (msg, html) = sample_rich_message();
        let mut draft = prepare_reply_draft(
            &msg,
            Some(&html),
            "Invoice #42",
            Some("T42".into()),
            false,
            &sample_aliases(),
            &ImageResolver::default(),
        );
        draft.body_plain = "First edit".into();
        let orig_header = draft.quoted.header.clone();

        let escaped_header = crate::html::tree::escape_text(&orig_header);
        for round in 1..=3 {
            let (plain, composed_html) = compose_body_parts(&draft);
            let html_str = composed_html.expect("rich quote html");
            assert_eq!(
                html_str.matches("data-superapp-quote=\"reply\"").count(),
                1,
                "quote nested on round {round}: {html_str}"
            );
            assert_eq!(
                html_str.matches(&escaped_header).count(),
                1,
                "attribution duplicated on round {round}: {html_str}"
            );
            let (re_body, re_quoted) = split_draft_quote(
                Some(&html_str),
                &plain,
                &draft.quoted.inline_parts,
                &ImageResolver::default(),
            );
            assert_eq!(re_body.trim(), "First edit");
            assert_eq!(re_quoted.header, orig_header);
            draft.body_plain = re_body;
            draft.quoted = re_quoted;
        }
    }
}
