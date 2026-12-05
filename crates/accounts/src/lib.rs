//! Shared Google identity, OAuth 2.0 PKCE union-scope consent, credential store, and
//! `accounts` table substrate shared across Superapp v2 Mail and Calendar.

pub mod credentials;
pub mod db;
pub mod oauth;

pub use credentials::{
    CallbackCredentialStore, CredError, CredResult, CredentialStore, MemoryCredentialStore,
    StoredSecret, VaultCredentialStore,
};
#[cfg(target_os = "macos")]
pub use credentials::MacKeychainStore;
pub use db::{
    ACCOUNTS_SCHEMA_VERSION, SharedAccountRow, count_pending_ops_for_account,
    find_account_by_email, find_account_by_google_sub, get_account, list_accounts,
    list_calendar_enabled_accounts, migrate_accounts_schema, set_account_calendar_error,
    set_account_services, upsert_google_account,
};
pub use oauth::{
    GMAIL_ONLY_SCOPES, GOOGLE_AUTH_URL, GOOGLE_TOKEN_URL, GOOGLE_USERINFO_URL, GoogleIdentity,
    GoogleOAuthExchange, GoogleTokenManager, PkceChallenge, ReconsentTarget,
    SCOPE_CALENDAR_EVENTS, SCOPE_CALENDAR_FREEBUSY, SCOPE_CALENDAR_FULL, SCOPE_CALENDAR_LIST_RO,
    SCOPE_EMAIL, SCOPE_GMAIL_FULL, SCOPE_GMAIL_MODIFY, SCOPE_GMAIL_SETTINGS, SCOPE_OPENID,
    SCOPE_PROFILE, ValidatedGoogleGrant, await_loopback_code, await_loopback_code_with_return,
    bind_loopback_listener, build_oauth_url_with_scopes, exchange_oauth_code_at,
    fetch_google_userinfo_at, parse_scope_set, refresh_access_token_at, scopes_cover_calendar,
    scopes_cover_mail, union_scopes, validate_and_merge_reconsent,
    validate_production_google_token_url, validate_production_google_userinfo_url,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn union_scopes_and_alias_coverage() {
        let mail_only = union_scopes(true, false);
        assert!(scopes_cover_mail(&mail_only));
        assert!(!scopes_cover_calendar(&mail_only));

        let both = union_scopes(true, true);
        assert!(scopes_cover_mail(&both));
        assert!(scopes_cover_calendar(&both));

        let cal_only = union_scopes(false, true);
        assert!(!scopes_cover_mail(&cal_only));
        assert!(scopes_cover_calendar(&cal_only));

        // Broad aliases also satisfy narrower checks.
        assert!(scopes_cover_mail(SCOPE_GMAIL_FULL));
        assert!(scopes_cover_calendar(SCOPE_CALENDAR_FULL));
    }

    #[test]
    fn production_oauth_endpoint_guards_reject_untrusted_hosts() {
        assert!(validate_production_google_token_url(GOOGLE_TOKEN_URL).is_ok());
        assert!(validate_production_google_token_url("https://evil.example/token").is_err());
        assert!(validate_production_google_userinfo_url(GOOGLE_USERINFO_URL).is_ok());
        assert!(validate_production_google_userinfo_url("http://127.0.0.1:9999/userinfo").is_err());
    }

    #[test]
    fn reconsent_rejects_mismatched_google_sub_and_partial_mail_drop() {
        let target = ReconsentTarget {
            account_id: "gm:alice@example.com".into(),
            existing_google_sub: "sub-alice-123".into(),
            existing_email: "alice@example.com".into(),
            existing_granted_scopes: union_scopes(true, false),
            existing_mail_enabled: true,
            existing_calendar_enabled: false,
            existing_secret: Some(StoredSecret::GmailOAuth {
                client_id: "cid".into(),
                client_secret: None,
                access_token: "old-at".into(),
                refresh_token: "old-rt".into(),
                expires_at_ms: 1000,
            }),
        };

        let exchange = GoogleOAuthExchange {
            secret: StoredSecret::GmailOAuth {
                client_id: "cid".into(),
                client_secret: None,
                access_token: "new-at".into(),
                refresh_token: "new-rt".into(),
                expires_at_ms: 999999,
            },
            granted_scopes: union_scopes(true, true),
            id_token: None,
            returned_refresh_token: true,
        };

        // 1. Different sub must fail cleanly.
        let wrong_id = GoogleIdentity {
            sub: "sub-bob-999".into(),
            email: "bob@example.com".into(),
            name: "Bob".into(),
        };
        assert!(
            validate_and_merge_reconsent(Some(&target), &wrong_id, &exchange, true, true).is_err()
        );

        // 1b. Empty new sub when target has verified google_sub -> FAIL CLOSED (prevents wrong-account overwrite)!
        let empty_sub_id = GoogleIdentity {
            sub: String::new(),
            email: "bob@example.com".into(),
            name: "Bob".into(),
        };
        let err_empty =
            validate_and_merge_reconsent(Some(&target), &empty_sub_id, &exchange, true, true)
                .unwrap_err();
        assert!(err_empty.contains("sub missing"), "unexpected error: {err_empty}");

        // 2. Same sub, but user unchecked Mail during Calendar re-consent -> rejected to protect Mail!
        let right_id = GoogleIdentity {
            sub: "sub-alice-123".into(),
            email: "alice@example.com".into(),
            name: "Alice".into(),
        };
        let cal_only_exchange = GoogleOAuthExchange {
            granted_scopes: union_scopes(false, true),
            ..exchange.clone()
        };
        let err =
            validate_and_merge_reconsent(Some(&target), &right_id, &cal_only_exchange, true, true)
                .unwrap_err();
        assert!(err.contains("Gmail"), "unexpected error: {err}");

        // 2b. Symmetric Calendar protection: existing Calendar-enabled account + mail-only consent -> rejected!
        let cal_target = ReconsentTarget {
            existing_mail_enabled: false,
            existing_calendar_enabled: true,
            ..target.clone()
        };
        let mail_only_exchange = GoogleOAuthExchange {
            granted_scopes: union_scopes(true, false),
            ..exchange.clone()
        };
        let err_cal = validate_and_merge_reconsent(
            Some(&cal_target),
            &right_id,
            &mail_only_exchange,
            true,
            false,
        )
        .unwrap_err();
        assert!(err_cal.contains("Calendar"), "unexpected error: {err_cal}");

        // 3. Same sub + union scopes -> succeeds with both enabled!
        let ok = validate_and_merge_reconsent(Some(&target), &right_id, &exchange, true, true)
            .unwrap();
        assert!(ok.mail_enabled);
        assert!(ok.calendar_enabled);
        assert!(ok.partial_warning.is_none());

        // 4. Missing refresh_token when expanding scopes -> fails instead of keeping narrow refresh token.
        let no_rt_exchange = GoogleOAuthExchange {
            secret: StoredSecret::GmailOAuth {
                client_id: "cid".into(),
                client_secret: None,
                access_token: "new-at".into(),
                refresh_token: String::new(),
                expires_at_ms: 999999,
            },
            returned_refresh_token: false,
            ..exchange.clone()
        };
        assert!(
            validate_and_merge_reconsent(Some(&target), &right_id, &no_rt_exchange, true, true)
                .is_err()
        );
    }

    #[test]
    fn migrate_legacy_mail_accounts_table_preserves_rows_and_sets_defaults() {
        let conn = superapp_storage::open_in_memory().unwrap();
        // Simulate legacy Mail v1 accounts table without shared columns.
        conn.execute_batch(
            "CREATE TABLE accounts (
                id TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                email TEXT NOT NULL,
                display_name TEXT NOT NULL DEFAULT '',
                api_url TEXT NOT NULL DEFAULT '',
                upload_url TEXT NOT NULL DEFAULT '',
                download_url TEXT NOT NULL DEFAULT '',
                remote_account_id TEXT NOT NULL DEFAULT '',
                sync_cursor TEXT NOT NULL DEFAULT '',
                folder_map_json TEXT NOT NULL DEFAULT '{}',
                last_synced_at INTEGER NOT NULL DEFAULT 0,
                last_error TEXT
            );
            INSERT INTO accounts (id, provider, email, display_name, sync_cursor)
            VALUES ('gm:andrey@example.com', 'gmail', 'andrey@example.com', 'Andrey', 'hist-42');",
        )
        .unwrap();

        migrate_accounts_schema(&conn).unwrap();
        // Second call must be a clean no-op.
        migrate_accounts_schema(&conn).unwrap();

        let acc = get_account(&conn, "gm:andrey@example.com")
            .unwrap()
            .unwrap();
        assert_eq!(acc.email, "andrey@example.com");
        assert_eq!(acc.sync_cursor, "hist-42");
        assert!(acc.mail_enabled);
        assert!(!acc.calendar_enabled);
        assert_eq!(acc.google_sub, "");

        // Reconnect updates google_sub + enables calendar without wiping sync_cursor!
        upsert_google_account(
            &conn,
            "gm:andrey@example.com",
            "andrey@example.com",
            "Andrey R.",
            "sub-777",
            &union_scopes(true, true),
            true,
            true,
        )
        .unwrap();
        let updated = get_account(&conn, "gm:andrey@example.com")
            .unwrap()
            .unwrap();
        assert_eq!(updated.sync_cursor, "hist-42");
        assert_eq!(updated.google_sub, "sub-777");
        assert!(updated.mail_enabled);
        assert!(updated.calendar_enabled);
        assert_eq!(list_calendar_enabled_accounts(&conn).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn token_manager_serializes_concurrent_refreshes_to_one_http_call() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);

        let srv = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut stream, _)) =
                    tokio::time::timeout(Duration::from_secs(2), listener.accept())
                        .await
                        .unwrap_or(Err(std::io::Error::other("timeout")))
                else {
                    break;
                };
                let n = hits_bg.fetch_add(1, Ordering::SeqCst) + 1;
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                tokio::time::sleep(Duration::from_millis(30)).await;
                let body = format!(
                    r#"{{"access_token":"fresh-tok-{n}","expires_in":3600,"token_type":"Bearer"}}"#
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let creds = Arc::new(MemoryCredentialStore::default());
        creds
            .set(
                "gm:alice@example.com",
                &StoredSecret::GmailOAuth {
                    client_id: "cid".into(),
                    client_secret: None,
                    access_token: "expired".into(),
                    refresh_token: "rt-1".into(),
                    expires_at_ms: 1,
                },
            )
            .unwrap();

        let mgr = Arc::new(GoogleTokenManager::with_token_url(
            creds,
            format!("http://{addr}/token"),
        ));

        let (r1, r2, r3) = tokio::join!(
            mgr.ensure_access_token("gm:alice@example.com"),
            mgr.ensure_access_token("gm:alice@example.com"),
            mgr.ensure_access_token("gm:alice@example.com"),
        );
        assert_eq!(r1.unwrap(), "fresh-tok-1");
        assert_eq!(r2.unwrap(), "fresh-tok-1");
        assert_eq!(r3.unwrap(), "fresh-tok-1");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        srv.abort();
    }
}
