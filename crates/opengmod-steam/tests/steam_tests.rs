use std::path::{Path, PathBuf};
use std::sync::Arc;

use opengmod_steam::auth::{
    AccountSession, AuthGate, AuthOutcome, AuthState, BoxFuture, LoginMethod, MemoryTokenStorage,
    QrLoginChallenge, QrPollStatus, SteamAuthBackend, TokenStorage, VAC_SUPPORTED,
};
use opengmod_steam::error::{SteamError, SteamGuardKind, SteamResult};
use opengmod_steam::ipc::{start_ipc_server, IpcConfig};
use opengmod_steam::profile::{
    avatar_filename, format_profile_vdf, parse_profile_vdf, read_profile_vdf,
    validate_avatar_jpeg, validate_steam_avatar_url, write_profile_vdf_atomic, PlayerProfile,
    MAX_AVATAR_BYTES,
};
use opengmod_steam::servers::{ServerEntry, ServerQueryBackend, ServerQueryFilter};
use opengmod_steam::workshop::{
    parse_published_file_details_json, parse_workshop_input, DownloadProgress, DownloadQueue,
    DownloadStatus, ExternalToolBackend, ExternalToolKind, NativeCdnBackend, WorkshopBackend,
    WorkshopClient,
};
use opengmod_steam::{build_http_client, SteamService};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};

const VALID_STEAMID64: &str = "76561198000000001";
const VALID_AVATAR_HASH: &str = "0123456789abcdef0123456789abcdef01234567";

struct MockAuthBackend {
    require_guard: bool,
    owns_gmod: Option<bool>,
}

impl SteamAuthBackend for MockAuthBackend {
    fn name(&self) -> &str {
        "mock_auth"
    }

    fn login_password<'a>(
        &'a self,
        username: &'a str,
        _password: &'a str,
    ) -> BoxFuture<'a, SteamResult<AuthOutcome>> {
        let username = username.to_owned();
        let require_guard = self.require_guard;
        let owns_gmod = self.owns_gmod;
        Box::pin(async move {
            if require_guard {
                Ok(AuthOutcome::GuardRequired {
                    kind: SteamGuardKind::Totp,
                })
            } else {
                Ok(AuthOutcome::LoggedIn {
                    session: AccountSession::new(
                        VALID_STEAMID64,
                        username.clone(),
                        format!("Persona {username}"),
                        None,
                        owns_gmod,
                    ),
                    refresh_token: Some("mock_refresh_token_123".into()),
                })
            }
        })
    }

    fn start_qr_login<'a>(&'a self) -> BoxFuture<'a, SteamResult<QrLoginChallenge>> {
        Box::pin(async {
            Ok(QrLoginChallenge {
                challenge_id: "qr_1".into(),
                challenge_url: "https://s.team/q/1/123".into(),
                expires_in_secs: 60,
            })
        })
    }

    fn poll_qr_login<'a>(
        &'a self,
        _challenge_id: &'a str,
    ) -> BoxFuture<'a, SteamResult<QrPollStatus>> {
        let owns_gmod = self.owns_gmod;
        Box::pin(async move {
            Ok(QrPollStatus::Completed {
                session: AccountSession::new(
                    VALID_STEAMID64,
                    "qr_user",
                    "QR User",
                    None,
                    owns_gmod,
                ),
                refresh_token: Some("qr_refresh_token".into()),
            })
        })
    }

    fn login_refresh_token<'a>(
        &'a self,
        account_name: &'a str,
        _refresh_token: &'a str,
    ) -> BoxFuture<'a, SteamResult<AuthOutcome>> {
        let account_name = account_name.to_owned();
        let owns_gmod = self.owns_gmod;
        Box::pin(async move {
            Ok(AuthOutcome::LoggedIn {
                session: AccountSession::new(
                    VALID_STEAMID64,
                    account_name.clone(),
                    account_name,
                    None,
                    owns_gmod,
                ),
                refresh_token: None,
            })
        })
    }

    fn submit_steam_guard<'a>(&'a self, code: &'a str) -> BoxFuture<'a, SteamResult<AuthOutcome>> {
        let code = code.to_owned();
        let owns_gmod = self.owns_gmod;
        Box::pin(async move {
            if code == "12345" {
                Ok(AuthOutcome::LoggedIn {
                    session: AccountSession::new(
                        VALID_STEAMID64,
                        "guarded_user",
                        "Guarded User",
                        None,
                        owns_gmod,
                    ),
                    refresh_token: Some("guarded_token".into()),
                })
            } else {
                Err(SteamError::InvalidCredentials("bad guard code".into()))
            }
        })
    }

    fn logout<'a>(&'a self) -> BoxFuture<'a, SteamResult<()>> {
        Box::pin(async { Ok(()) })
    }
}

struct MockWorkshopBackend {
    fail_with: Option<String>,
}

impl WorkshopBackend for MockWorkshopBackend {
    fn name(&self) -> &str {
        "mock_workshop"
    }

    fn download<'a>(
        &'a self,
        workshop_id: u64,
        output_dir: &'a Path,
        progress: mpsc::Sender<DownloadProgress>,
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, SteamResult<PathBuf>> {
        let fail_with = self.fail_with.clone();
        let output = output_dir.join(format!("{workshop_id}.gma"));
        Box::pin(async move {
            if *cancel.borrow() {
                return Err(SteamError::Cancelled);
            }
            if let Some(msg) = fail_with {
                return Err(SteamError::Protocol(msg));
            }
            let _ = progress
                .send(DownloadProgress {
                    bytes_downloaded: 50,
                    total_bytes: 100,
                })
                .await;
            let _ = progress
                .send(DownloadProgress {
                    bytes_downloaded: 100,
                    total_bytes: 100,
                })
                .await;
            Ok(output)
        })
    }
}

struct MockServerBackend;

impl ServerQueryBackend for MockServerBackend {
    fn name(&self) -> &str {
        "mock_servers"
    }

    fn query_servers<'a>(
        &'a self,
        _filter: &'a ServerQueryFilter,
    ) -> BoxFuture<'a, SteamResult<Vec<ServerEntry>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn request_auth_ticket<'a>(
        &'a self,
        _app_id: u32,
    ) -> BoxFuture<'a, SteamResult<Option<String>>> {
        Box::pin(async { Ok(Some("deadbeef".into())) })
    }
}

async fn send_raw_http(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: Option<&str>,
) -> (u16, serde_json::Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let payload = body.unwrap_or("");
    let auth_header = bearer
        .map(|tok| format!("Authorization: Bearer {tok}\r\n"))
        .unwrap_or_default();
    let content_headers = if body.is_some() {
        format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        )
    } else {
        String::new()
    };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\n{auth_header}{content_headers}Connection: close\r\n\r\n{payload}"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8(raw).unwrap();
    let (head, body_str) = text.split_once("\r\n\r\n").unwrap();
    let status_line = head.lines().next().unwrap();
    let status: u16 = status_line.split_whitespace().nth(1).unwrap().parse().unwrap();
    let json: serde_json::Value = serde_json::from_str(body_str).unwrap();
    (status, json)
}

#[test]
fn parse_workshop_input_variants() {
    let sample = r#"
        # comment line should be ignored
        104691717
        https://steamcommunity.com/sharedfiles/filedetails/?id=104691717
        https://steamcommunity.com/sharedfiles/filedetails/?id=2840031720&searchtext=sandbox
        http://steamcommunity.com/workshop/filedetails/?id=1580098409
        not-a-valid-id, 2840031720; 999999999
        https://evil.example.com/sharedfiles/filedetails/?id=12345
        0
    "#;
    assert_eq!(
        parse_workshop_input(sample),
        vec![104691717, 2840031720, 1580098409, 999999999]
    );
}

#[tokio::test]
async fn auth_gate_blocks_all_online_methods_when_logged_out() {
    let svc = SteamService::new().unwrap();
    assert!(!svc.is_logged_in());

    assert!(matches!(svc.get_profile(), Err(SteamError::LoginRequired)));
    assert!(matches!(
        svc.sync_profile_vdf(Path::new(".")).await,
        Err(SteamError::LoginRequired)
    ));
    assert!(matches!(
        svc.get_workshop_info(12345).await,
        Err(SteamError::LoginRequired)
    ));
    assert!(matches!(
        svc.get_collection_info(12345).await,
        Err(SteamError::LoginRequired)
    ));
    assert!(matches!(
        svc.enqueue_download(12345, None, PathBuf::from("out")),
        Err(SteamError::LoginRequired)
    ));
    assert!(matches!(
        svc.query_servers(&ServerQueryFilter::default()).await,
        Err(SteamError::LoginRequired)
    ));
    assert!(matches!(
        svc.request_auth_ticket(None).await,
        Err(SteamError::LoginRequired)
    ));
}

#[test]
fn auth_gate_forces_vac_unsupported_and_redacts_secrets() {
    let gate = AuthGate::new();
    let mut forged = AccountSession::new(VALID_STEAMID64, "acct", "Name", None, Some(true));
    forged.vac_supported = true;
    gate.set_state(AuthState::LoggedIn(forged));

    let session = gate.require_session().unwrap();
    assert!(!session.vac_supported);
    assert!(!VAC_SUPPORTED);

    let pw_dbg = format!(
        "{:?}",
        LoginMethod::Password {
            username: "alice".into(),
            password: "super-secret-password".into(),
        }
    );
    assert!(!pw_dbg.contains("super-secret-password"));
    assert!(pw_dbg.contains("[REDACTED]"));

    let tok_dbg = format!(
        "{:?}",
        LoginMethod::RefreshToken {
            account_name: "alice".into(),
            refresh_token: "super-secret-token".into(),
        }
    );
    assert!(!tok_dbg.contains("super-secret-token"));
    assert!(tok_dbg.contains("[REDACTED]"));
}

#[test]
fn profile_vdf_roundtrip_and_avatar_validation() {
    let avatar_url = format!("https://avatars.steamstatic.com/{VALID_AVATAR_HASH}_full.jpg");
    assert_eq!(
        validate_steam_avatar_url(&avatar_url),
        Some(avatar_url.as_str())
    );
    let legacy_url = format!(
        "https://steamcdn-a.akamaihd.net/steamcommunity/public/images/avatars/01/{VALID_AVATAR_HASH}_medium.jpg"
    );
    assert_eq!(
        validate_steam_avatar_url(&legacy_url),
        Some(legacy_url.as_str())
    );
    assert_eq!(
        validate_steam_avatar_url("https://evil.example.com/0123456789abcdef0123456789abcdef01234567.jpg"),
        None
    );

    let profile = PlayerProfile::new(
        VALID_STEAMID64,
        Some("Player \"Quoted\" \\ Name".into()),
        Some(avatar_url),
    )
    .unwrap();
    let vdf_text = format_profile_vdf(&profile);
    let reparsed = parse_profile_vdf(&vdf_text).unwrap();
    assert_eq!(reparsed.steamid64, VALID_STEAMID64);
    assert_eq!(
        reparsed.personaname.as_deref(),
        Some("Player \"Quoted\" \\ Name")
    );

    let fake_jpeg = [0xFFu8, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];
    assert!(validate_avatar_jpeg(&fake_jpeg).is_ok());
    assert!(validate_avatar_jpeg(&vec![0xFF; MAX_AVATAR_BYTES + 1]).is_err());

    let dir = tempdir().unwrap();
    let vdf_path = write_profile_vdf_atomic(dir.path(), &profile, Some(&fake_jpeg)).unwrap();
    assert!(vdf_path.is_file());
    let expected_avatar = dir.path().join("cfg").join(avatar_filename(VALID_STEAMID64));
    assert_eq!(std::fs::read(&expected_avatar).unwrap(), fake_jpeg);

    let disk_profile = read_profile_vdf(dir.path()).unwrap();
    assert_eq!(disk_profile.steamid64, VALID_STEAMID64);
    assert_eq!(
        disk_profile.avatar.as_deref(),
        Some(avatar_filename(VALID_STEAMID64).as_str())
    );
}

#[tokio::test]
async fn login_guard_and_token_storage_flow() {
    let storage = Arc::new(MemoryTokenStorage::new());
    let http = build_http_client().unwrap();
    let svc = SteamService::with_backends(
        Arc::new(MockAuthBackend {
            require_guard: true,
            owns_gmod: Some(true),
        }),
        storage.clone(),
        Arc::new(NativeCdnBackend),
        Arc::new(MockServerBackend),
        http,
    )
    .unwrap();

    let state = svc.login_password("alice", "pw").await.unwrap();
    assert_eq!(
        state,
        AuthState::AwaitingSteamGuard {
            kind: SteamGuardKind::Totp
        }
    );
    assert!(!svc.is_logged_in());

    let final_state = svc.submit_steam_guard("12345").await.unwrap();
    assert!(matches!(final_state, AuthState::LoggedIn(_)));
    assert_eq!(
        storage.load_refresh_token("guarded_user").unwrap().as_deref(),
        Some("guarded_token")
    );

    let ticket = svc.request_auth_ticket(None).await.unwrap();
    assert!(ticket.granted);
    assert!(!ticket.vac_supported);
    assert_eq!(ticket.ticket_hex.as_deref(), Some("deadbeef"));

    svc.logout().await.unwrap();
    assert!(!svc.is_logged_in());
    assert_eq!(storage.load_refresh_token("guarded_user").unwrap(), None);
}

#[tokio::test]
async fn download_queue_lifecycle() {
    let gate = AuthGate::new();
    gate.set_state(AuthState::LoggedIn(AccountSession::new(
        VALID_STEAMID64,
        "alice",
        "Alice",
        None,
        Some(true),
    )));

    // 1. Successful completion path.
    let client = WorkshopClient::new(
        gate.clone(),
        build_http_client().unwrap(),
        Arc::new(MockWorkshopBackend { fail_with: None }),
    );
    let mut rx = client.queue().subscribe();
    let completed = client
        .enqueue_and_run_download(104691717, Some("Test Addon".into()), PathBuf::from("out"))
        .await
        .unwrap();
    assert!(matches!(completed.status, DownloadStatus::Completed { .. }));
    assert!((completed.progress_percent - 100.0).abs() < f32::EPSILON);
    assert!(rx.try_recv().is_ok());

    // 2. Honest failure path with NativeCdnBackend.
    let native_client = WorkshopClient::new(
        gate.clone(),
        build_http_client().unwrap(),
        Arc::new(NativeCdnBackend),
    );
    let failed = native_client
        .enqueue_and_run_download(200, None, PathBuf::from("out"))
        .await
        .unwrap();
    assert!(matches!(failed.status, DownloadStatus::Failed { .. }));

    // 3. Cancellation path.
    let queue = DownloadQueue::new();
    let (task, cancel_rx) = queue.enqueue(300, None, PathBuf::from("out"));
    assert_eq!(task.status, DownloadStatus::Queued);
    let cancelled = queue.cancel(&task.task_id).unwrap();
    assert_eq!(cancelled.status, DownloadStatus::Cancelled);
    assert!(*cancel_rx.borrow());
}

#[test]
fn parse_published_file_details_json_and_external_args() {
    let sample = serde_json::json!({
        "response": {
            "publishedfiledetails": [{
                "result": 1,
                "publishedfileid": "104691717",
                "title": "Wiremod",
                "description": "Electronics addon",
                "creator": "76561198000000001",
                "file_size": "123456",
                "preview_url": "https://steamuserimages-a.akamaihd.net/ugc/example.jpg",
                "consumer_app_id": 4000,
                "time_updated": 1700000000,
                "tags": [{ "tag": "Tool" }, { "tag": "Fun" }],
                "children": [{ "publishedfileid": "999" }]
            }]
        }
    });
    let item = parse_published_file_details_json(&sample).unwrap();
    assert_eq!(item.published_file_id, 104691717);
    assert_eq!(item.title, "Wiremod");
    assert_eq!(item.file_size, 123456);
    assert_eq!(item.tags, vec!["Tool", "Fun"]);
    assert_eq!(item.required_items, vec![999]);

    let missing = serde_json::json!({
        "response": { "publishedfiledetails": [{ "result": 9 }] }
    });
    assert!(matches!(
        parse_published_file_details_json(&missing),
        Err(SteamError::NotFound(_))
    ));

    let ext = ExternalToolBackend::new(
        ExternalToolKind::SteamCmd,
        PathBuf::from("steamcmd.exe"),
        4000,
    );
    let args = ext.build_args(104691717, Path::new("dl"));
    assert!(args.contains(&"+workshop_download_item".to_owned()));
    assert!(args.contains(&"104691717".to_owned()));
}

#[tokio::test]
async fn ipc_loopback_auth_and_login_gate() {
    let non_loopback: std::net::SocketAddr = "0.0.0.0:0".parse().unwrap();
    assert!(IpcConfig::loopback(non_loopback).is_err());

    let http = build_http_client().unwrap();
    let svc = SteamService::with_backends(
        Arc::new(MockAuthBackend {
            require_guard: false,
            owns_gmod: Some(true),
        }),
        Arc::new(MemoryTokenStorage::new()),
        Arc::new(MockWorkshopBackend { fail_with: None }),
        Arc::new(MockServerBackend),
        http,
    )
    .unwrap();

    let handle = start_ipc_server(svc.clone(), IpcConfig::loopback_ephemeral())
        .await
        .unwrap();
    let addr = handle.addr();
    assert!(addr.ip().is_loopback());
    let token = handle.bearer_token().to_owned();
    assert!(token.len() >= 64);

    // Health endpoint requires no auth.
    let (status, body) = send_raw_http(addr, "GET", "/v1/health", None, None).await;
    assert_eq!(status, 200);
    assert_eq!(body["ok"], true);
    assert_eq!(body["logged_in"], false);
    assert_eq!(body["vac_supported"], false);

    // Protected endpoints reject missing/bad Bearer token.
    let (status, _) = send_raw_http(addr, "GET", "/v1/status", None, None).await;
    assert_eq!(status, 401);
    let (status, _) = send_raw_http(addr, "GET", "/v1/status", Some("wrong"), None).await;
    assert_eq!(status, 401);

    // Login gate returns 403 while logged out.
    for (method, path, payload) in [
        ("GET", "/v1/profile", None),
        ("GET", "/v1/workshop/info/104691717", None),
        (
            "POST",
            "/v1/workshop/download",
            Some(r#"{"workshop_id":104691717,"output_dir":"out"}"#),
        ),
        ("GET", "/v1/servers?limit=5", None),
        ("POST", "/v1/auth/ticket", Some(r#"{"app_id":4000}"#)),
    ] {
        let (st, err_body) = send_raw_http(addr, method, path, Some(&token), payload).await;
        assert_eq!(st, 403, "expected 403 for {method} {path}");
        assert_eq!(err_body["error"]["code"], "login_required");
    }

    // Log in via mock backend and verify authenticated endpoints succeed.
    svc.login_password("alice", "pw").await.unwrap();

    let (status, health) = send_raw_http(addr, "GET", "/v1/health", None, None).await;
    assert_eq!(status, 200);
    assert_eq!(health["logged_in"], true);
    assert_eq!(health["vac_supported"], false);

    let (status, profile) = send_raw_http(addr, "GET", "/v1/profile", Some(&token), None).await;
    assert_eq!(status, 200);
    assert_eq!(profile["data"]["steamid64"], VALID_STEAMID64);
    assert_eq!(profile["data"]["vac_supported"], false);

    let (status, ticket) = send_raw_http(
        addr,
        "POST",
        "/v1/auth/ticket",
        Some(&token),
        Some(r#"{"app_id":4000}"#),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(ticket["data"]["vac_supported"], false);
    assert_eq!(ticket["data"]["granted"], true);

    handle.shutdown().await;
}

struct RotatingQrAuthBackend {
    step: std::sync::Mutex<u32>,
}

impl SteamAuthBackend for RotatingQrAuthBackend {
    fn name(&self) -> &str {
        "rotating_qr_mock"
    }

    fn login_password<'a>(
        &'a self,
        _username: &'a str,
        _password: &'a str,
    ) -> BoxFuture<'a, SteamResult<AuthOutcome>> {
        Box::pin(async { Err(SteamError::Unsupported("unused".into())) })
    }

    fn start_qr_login<'a>(&'a self) -> BoxFuture<'a, SteamResult<QrLoginChallenge>> {
        Box::pin(async {
            Ok(QrLoginChallenge {
                challenge_id: "rot_1".into(),
                challenge_url: "https://s.team/q/1/initial".into(),
                expires_in_secs: 120,
            })
        })
    }

    fn poll_qr_login<'a>(
        &'a self,
        _challenge_id: &'a str,
    ) -> BoxFuture<'a, SteamResult<QrPollStatus>> {
        let mut step = self.step.lock().unwrap();
        *step += 1;
        let current = *step;
        Box::pin(async move {
            match current {
                1 => Ok(QrPollStatus::Pending),
                2 => Ok(QrPollStatus::Rotated {
                    challenge_url: "https://s.team/q/1/rotated".into(),
                }),
                _ => Ok(QrPollStatus::Completed {
                    session: AccountSession::new(
                        VALID_STEAMID64,
                        "qr_acct",
                        "QR Persona",
                        None,
                        None,
                    ),
                    refresh_token: Some("SECRET_SHOULD_NOT_APPEAR_IN_LOGS".into()),
                }),
            }
        })
    }

    fn login_refresh_token<'a>(
        &'a self,
        _account_name: &'a str,
        _refresh_token: &'a str,
    ) -> BoxFuture<'a, SteamResult<AuthOutcome>> {
        Box::pin(async { Err(SteamError::Unsupported("unused".into())) })
    }

    fn submit_steam_guard<'a>(&'a self, _code: &'a str) -> BoxFuture<'a, SteamResult<AuthOutcome>> {
        Box::pin(async { Err(SteamError::Unsupported("unused".into())) })
    }

    fn logout<'a>(&'a self) -> BoxFuture<'a, SteamResult<()>> {
        Box::pin(async { Ok(()) })
    }
}

struct FailingTokenStorage;

impl TokenStorage for FailingTokenStorage {
    fn load_refresh_token(&self, _account_name: &str) -> SteamResult<Option<String>> {
        Ok(None)
    }

    fn save_refresh_token(&self, _account_name: &str, _token: &str) -> SteamResult<()> {
        Err(SteamError::Storage("simulated credential store failure".into()))
    }

    fn delete_refresh_token(&self, _account_name: &str) -> SteamResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn qr_rotation_logging_and_nonfatal_token_storage_failure() {
    let svc = SteamService::with_backends(
        Arc::new(RotatingQrAuthBackend {
            step: std::sync::Mutex::new(0),
        }),
        Arc::new(FailingTokenStorage),
        Arc::new(NativeCdnBackend),
        Arc::new(MockServerBackend),
        build_http_client().unwrap(),
    )
    .unwrap();

    let ch = svc.start_qr_login().await.unwrap();
    assert_eq!(ch.challenge_url, "https://s.team/q/1/initial");

    // 1. Pending keeps initial URL.
    let s1 = svc.poll_qr_login(&ch.challenge_id).await.unwrap();
    assert_eq!(
        s1,
        AuthState::AwaitingQr {
            challenge_url: "https://s.team/q/1/initial".into()
        }
    );

    // 2. Rotated updates challenge_url immediately.
    let s2 = svc.poll_qr_login(&ch.challenge_id).await.unwrap();
    assert_eq!(
        s2,
        AuthState::AwaitingQr {
            challenge_url: "https://s.team/q/1/rotated".into()
        }
    );

    // 3. Completed transitions to LoggedIn even if TokenStorage write fails,
    //    and records a warning without leaking the secret token.
    let s3 = svc.poll_qr_login(&ch.challenge_id).await.unwrap();
    assert!(matches!(s3, AuthState::LoggedIn(_)));
    assert!(svc.is_logged_in());

    let logs = svc.logs();
    assert!(!logs.is_empty());
    assert!(logs.iter().any(|e| e.level == "warn" && e.scope == "token"));
    assert!(logs
        .iter()
        .all(|e| !e.message.contains("SECRET_SHOULD_NOT_APPEAR_IN_LOGS")));
}
