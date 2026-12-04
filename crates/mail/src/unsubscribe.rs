//! 1-Click `List-Unsubscribe` parser and RFC 8058 executor.
//!
//! Priority:
//! 1. RFC 8058 One-Click HTTPS POST (`List-Unsubscribe=One-Click`) when `List-Unsubscribe-Post` is present.
//! 2. `mailto:` URI -> returns a prefilled `MailtoPayload` for `mail.draft`.
//! 3. Plain `https://` URI -> returns URL to open in OS browser.

use std::time::Duration;

use reqwest::Client;
use superapp_core::mail_model::MailtoPayload;

use crate::images::resolve_public_target;
use crate::mime::parse_mailto_uri;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnsubscribePlan {
    OneClickPost(String),
    Mailto(MailtoPayload),
    OpenBrowser(String),
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnsubscribeResult {
    PostedOneClick(String),
    OpenDraft(MailtoPayload),
    OpenBrowser(String),
    Error(String),
}

/// Parses `List-Unsubscribe` and `List-Unsubscribe-Post` headers into an executable plan.
pub fn plan_unsubscribe(header_value: &str, post_header: Option<&str>) -> UnsubscribePlan {
    let mut https_url: Option<String> = None;
    let mut mailto_payload: Option<MailtoPayload> = None;

    let mut rest = header_value;
    while let Some(open) = rest.find('<') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('>') else {
            break;
        };
        let uri = rest[..close].trim();
        rest = &rest[close + 1..];

        let lower = uri.to_ascii_lowercase();
        if lower.starts_with("https://") && https_url.is_none() {
            https_url = Some(uri.to_string());
        } else if lower.starts_with("mailto:") && mailto_payload.is_none() {
            mailto_payload = parse_mailto_uri(uri);
        }
    }

    let supports_one_click = post_header.is_some_and(|p| {
        p.trim()
            .split(';')
            .next()
            .is_some_and(|tok| tok.trim().eq_ignore_ascii_case("List-Unsubscribe=One-Click"))
    });

    if supports_one_click && let Some(url) = https_url {
        return UnsubscribePlan::OneClickPost(url);
    }
    if let Some(m) = mailto_payload {
        return UnsubscribePlan::Mailto(m);
    }
    if let Some(url) = https_url {
        return UnsubscribePlan::OpenBrowser(url);
    }
    UnsubscribePlan::None
}

/// Executes the parsed unsubscribe plan (SSRF-checked for RFC 8058 POST).
pub async fn execute_unsubscribe(
    header_value: &str,
    post_header: Option<&str>,
) -> UnsubscribeResult {
    match plan_unsubscribe(header_value, post_header) {
        UnsubscribePlan::OneClickPost(url) => {
            let (parsed, host, addrs) = match resolve_public_target(&url).await {
                Ok(v) => v,
                Err(e) => return UnsubscribeResult::Error(format!("unsubscribe blocked: {e}")),
            };
            let client = match Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(12))
                .user_agent("SuperappMail/2.0")
                .resolve_to_addrs(&host, &addrs)
                .build()
            {
                Ok(c) => c,
                Err(e) => return UnsubscribeResult::Error(e.to_string()),
            };
            match client
                .post(parsed)
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body("List-Unsubscribe=One-Click")
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    UnsubscribeResult::PostedOneClick(url)
                }
                Ok(resp) if resp.status().is_redirection() => {
                    // RFC 8058 prohibits silently treating an unfollowed redirect as completed;
                    // hand off to browser so the user can confirm explicitly.
                    UnsubscribeResult::OpenBrowser(url)
                }
                Ok(resp) => UnsubscribeResult::Error(format!(
                    "unsubscribe endpoint returned HTTP {}",
                    resp.status().as_u16()
                )),
                Err(e) => UnsubscribeResult::Error(format!("unsubscribe POST failed: {e}")),
            }
        }
        UnsubscribePlan::Mailto(payload) => UnsubscribeResult::OpenDraft(payload),
        UnsubscribePlan::OpenBrowser(url) => UnsubscribeResult::OpenBrowser(url),
        UnsubscribePlan::None => {
            UnsubscribeResult::Error("No valid List-Unsubscribe URI found".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc8058_one_click_preferred_over_mailto_and_browser_fallback() {
        let hdr = "<mailto:unsub@news.example.com?subject=unsubscribe>, <https://news.example.com/unsub/123>";
        assert_eq!(
            plan_unsubscribe(hdr, Some("List-Unsubscribe=One-Click")),
            UnsubscribePlan::OneClickPost("https://news.example.com/unsub/123".into())
        );
        assert!(matches!(
            plan_unsubscribe(hdr, None),
            UnsubscribePlan::Mailto(p) if p.to == "unsub@news.example.com"
        ));
        assert_eq!(
            plan_unsubscribe("<https://news.example.com/unsub/123>", None),
            UnsubscribePlan::OpenBrowser("https://news.example.com/unsub/123".into())
        );
    }
}
