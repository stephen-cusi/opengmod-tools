use std::path::{Path, PathBuf};
use std::sync::Arc;

use opengmod_steam::auth::{
    AccountSession, AuthGate, AuthOutcome, AuthState, BoxFuture, LoginMethod, MemoryTokenStorage,
    QrLoginChallenge, QrPollStatus, SteamAuthBackend, TokenStorage, VAC_SUPPORTED,
};
use opengmod_steam::error::{SteamError, SteamGuardKind, SteamResult};
use opengmod_steam::ipc::{
    default_ipc_discovery_path, start_ipc_server, start_ipc_server_with_options, IpcConfig,
    IpcDiscoveryFile, IpcServerOptions, UiFocusRequest, IPC_DISCOVERY_FILE_NAME,
};
use opengmod_steam::profile::{
    avatar_filename, format_profile_vdf, parse_profile_vdf, read_profile_vdf,
    validate_avatar_jpeg, validate_steam_avatar_url, write_profile_vdf_atomic, PlayerProfile,
    MAX_AVATAR_BYTES,
};
use opengmod_steam::servers::{ServerEntry, ServerQueryBackend, ServerQueryFilter};
use opengmod_steam::workshop::{
    build_workshop_browse_url, parse_published_file_details_json, parse_workshop_browse_html,
    parse_workshop_input, DownloadProgress, DownloadQueue, DownloadStatus, ExternalToolBackend,
    ExternalToolKind, NativeCdnBackend, WorkshopBackend, WorkshopBrowseQuery, WorkshopBrowseSort,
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
    send_raw_http_with_user_agent(addr, method, path, bearer, body, None).await
}

async fn send_raw_http_with_user_agent(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: Option<&str>,
    user_agent: Option<&str>,
) -> (u16, serde_json::Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let payload = body.unwrap_or("");
    let auth_header = bearer
        .map(|tok| format!("Authorization: Bearer {tok}\r\n"))
        .unwrap_or_default();
    let user_agent_header = user_agent
        .map(|ua| format!("User-Agent: {ua}\r\n"))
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
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\n{auth_header}{user_agent_header}{content_headers}Connection: close\r\n\r\n{payload}"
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
async fn auth_gate_blocks_account_and_download_methods_when_logged_out() {
    let svc = SteamService::new().unwrap();
    assert!(!svc.is_logged_in());

    assert!(matches!(svc.get_profile(), Err(SteamError::LoginRequired)));
    assert!(matches!(
        svc.sync_profile_vdf(Path::new(".")).await,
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

    // Public read-only Workshop methods do NOT fail with LoginRequired when logged out.
    // (Pass ID 0 so validation runs locally with zero network dependency.)
    assert!(matches!(
        svc.get_workshop_info(0).await,
        Err(SteamError::InvalidInput(_))
    ));
    assert!(matches!(
        svc.get_collection_info(0).await,
        Err(SteamError::InvalidInput(_))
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

#[test]
fn completed_task_reports_measured_payload_bytes() {
    let queue = DownloadQueue::new();
    let dir = tempdir().unwrap();
    let item_dir = dir.path().join("3859014059");
    std::fs::create_dir_all(&item_dir).unwrap();
    std::fs::write(item_dir.join("gmpublisher.gma"), vec![0u8; 4096]).unwrap();

    let (task, _cancel) = queue.enqueue(3859014059, Some("Measured".into()), item_dir.clone());
    queue.mark_completed(&task.task_id, item_dir);

    let done = queue.get(&task.task_id).unwrap();
    assert!(matches!(done.status, DownloadStatus::Completed { .. }));
    assert_eq!(done.total_bytes, 4096);
    assert_eq!(done.bytes_downloaded, 4096);
    assert!((done.progress_percent - 100.0).abs() < f32::EPSILON);
}

#[tokio::test]
async fn download_queue_lifecycle() {
    let dir = tempdir().unwrap();
    let queue = DownloadQueue::new();
    let mut rx = queue.subscribe();

    // 1. Successful completion path (offline; queue measured output bytes).
    let item_dir = dir.path().join("104691717");
    let (task, cancel_rx) =
        queue.enqueue(104691717, Some("Test Addon".into()), item_dir.clone());
    assert_eq!(task.status, DownloadStatus::Queued);
    queue.update_progress(&task.task_id, 50, 100);
    assert!(matches!(
        queue.get(&task.task_id).unwrap().status,
        DownloadStatus::Downloading { .. }
    ));
    std::fs::create_dir_all(&item_dir).unwrap();
    std::fs::write(item_dir.join("payload.bin"), vec![7u8; 2048]).unwrap();
    queue.mark_completed(&task.task_id, item_dir.clone());
    let completed = queue.get(&task.task_id).unwrap();
    assert!(matches!(completed.status, DownloadStatus::Completed { .. }));
    assert!((completed.progress_percent - 100.0).abs() < f32::EPSILON);
    assert_eq!(completed.bytes_downloaded, 2048);
    assert!(rx.try_recv().is_ok());
    assert!(*cancel_rx.borrow() == false);

    // 2. Honest failure path.
    let (failed_task, _failed_cancel) = queue.enqueue(200, None, dir.path().join("200"));
    queue.mark_failed(&failed_task.task_id, "native backend unavailable".into());
    assert!(matches!(
        queue.get(&failed_task.task_id).unwrap().status,
        DownloadStatus::Failed { .. }
    ));

    // 3. Cancellation path.
    let (cancel_task, cancel_rx) = queue.enqueue(300, None, dir.path().join("300"));
    assert_eq!(cancel_task.status, DownloadStatus::Queued);
    let cancelled = queue.cancel(&cancel_task.task_id).unwrap();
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
                "hcontent_file": "987654321",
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
    assert_eq!(item.hcontent_file, 987654321);
    assert_eq!(item.consumer_app_id, Some(4000));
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

    // Login gate returns 403 while logged out for account/download/server/ticket routes.
    for (method, path, payload) in [
        ("GET", "/v1/profile", None),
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

    // Public read-only workshop info route is NOT blocked by login gate (still requires Bearer token).
    let (st, _) = send_raw_http(addr, "GET", "/v1/workshop/info/0", None, None).await;
    assert_eq!(st, 401);
    let (st, err_body) = send_raw_http(addr, "GET", "/v1/workshop/info/0", Some(&token), None).await;
    assert_eq!(st, 400);
    assert_eq!(err_body["error"]["code"], "invalid_input");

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

#[test]
fn workshop_browse_url_builder_and_sort_serde() {
    let q = WorkshopBrowseQuery {
        search_text: Some("wire mod".into()),
        sort: WorkshopBrowseSort::MostPopular,
        tag: Some("Tool".into()),
        tags: vec![],
        page: 2,
        days: None,
    };
    let url = build_workshop_browse_url(&q).unwrap();
    assert!(url.starts_with("https://steamcommunity.com/workshop/browse/?"));
    assert!(url.contains("appid=4000"));
    assert!(url.contains("section=readytouseitems"));
    assert!(url.contains("browsesort=mostpopular"));
    assert!(url.contains("actualsort=mostpopular"));
    assert!(url.contains("p=2"));
    assert!(url.contains("days=7"));
    assert!(url.contains("searchtext=wire+mod"));
    assert!(url.contains("requiredtags%5B%5D=Tool"));

    let json = serde_json::to_string(&q).unwrap();
    assert!(json.contains("\"mostpopular\""));
    let roundtrip: WorkshopBrowseQuery = serde_json::from_str(&json).unwrap();
    assert_eq!(roundtrip, q);
}

#[test]
fn parses_workshop_browse_html_fixture_safely() {
    let html = r#"
    <html><body>
      <div class="workshopBrowseItems">
        <div class="workshopItem">
          <a href="https://steamcommunity.com/sharedfiles/filedetails/?id=104691717" data-publishedfileid="104691717">
            <div class="workshopItemPreviewHolder">
              <img class="workshopItemPreviewImage" src="https://images.steamusercontent.com/ugc/111/222/?imw=268&amp;imh=268">
            </div>
          </a>
          <img class="fileRating" src="https://community.fastly.steamstatic.com/public/images/sharedfiles/5-star.png">
          <a href="https://steamcommunity.com/sharedfiles/filedetails/?id=104691717">
            <div class="workshopItemTitle">Wiremod &amp; Tools &lt;v3&gt; &#39;Official&#39;</div>
          </a>
          <div class="workshopItemAuthorName">by&nbsp;<a href="https://steamcommunity.com/id/wireteam/">Wire &amp; Co</a></div>
        </div>

        <div class="workshopItem">
          <a href="https://steamcommunity.com/sharedfiles/filedetails/?id=2840031720">
            <div class="workshopItemPreviewHolder">
              <img class="workshopItemPreviewImage" src="http://insecure.example.com/bad.jpg">
            </div>
          </a>
          <img class="fileRating" src="https://community.fastly.steamstatic.com/public/images/sharedfiles/not-yet.png">
          <a href="https://steamcommunity.com/sharedfiles/filedetails/?id=2840031720">
            <div class="workshopItemTitle">No Preview &#x2605; Item</div>
          </a>
          <div class="workshopItemAuthorName"></div>
        </div>

        <!-- duplicate ID should be skipped -->
        <div class="workshopItem" data-publishedfileid="104691717">
          <div class="workshopItemTitle">Duplicate</div>
        </div>
      </div>

      <div class="workshopBrowsePaging">
        <div class="workshopBrowsePagingInfo">Showing 1-30 of 1,234,567 entries</div>
        <div class="workshopBrowsePagingControls">
          <a class="pagelink" href="?p=1">1</a>
          <a class="pagelink" href="?p=2">2</a>
          <a class="pagelink" href="?p=42">42</a>
        </div>
      </div>
    </body></html>
    "#;

    let res = parse_workshop_browse_html(
        html,
        1,
        "https://steamcommunity.com/workshop/browse/?appid=4000".into(),
    );
    assert_eq!(res.page, 1);
    assert_eq!(res.total_items, Some(1_234_567));
    assert_eq!(res.total_pages, Some(42));
    assert_eq!(res.items.len(), 2);

    let first = &res.items[0];
    assert_eq!(first.id, 104691717);
    assert_eq!(first.title, "Wiremod & Tools <v3> 'Official'");
    assert_eq!(first.author, "Wire & Co");
    assert_eq!(
        first.author_url.as_deref(),
        Some("https://steamcommunity.com/id/wireteam/")
    );
    assert_eq!(
        first.preview_url.as_deref(),
        Some("https://images.steamusercontent.com/ugc/111/222/?imw=268&imh=268")
    );
    assert_eq!(first.rating_stars, Some(5));
    assert_eq!(
        first.file_url,
        "https://steamcommunity.com/sharedfiles/filedetails/?id=104691717"
    );

    let second = &res.items[1];
    assert_eq!(second.id, 2840031720);
    assert_eq!(second.preview_url, None); // http:// rejected
    assert_eq!(second.rating_stars, None); // not-yet.png
    assert_eq!(second.author, "未知作者");
    assert!(!second.title.contains("&#x"));
}

#[test]
fn workshop_browse_url_builder_supports_multiple_tags_and_dedup() {
    let q = WorkshopBrowseQuery {
        search_text: None,
        sort: WorkshopBrowseSort::Trend,
        tag: Some("Tool".into()),
        tags: vec![
            "tool".into(),
            "Addon".into(),
            "addon".into(),
            "".into(),
            "all".into(),
            "ALL".into(),
            "全部".into(),
            "Wire Mod".into(),
            "  weapon  ".into(),
        ],
        page: 1,
        days: Some(7),
    };
    let url = build_workshop_browse_url(&q).unwrap();
    assert_eq!(url.matches("requiredtags%5B%5D=Tool").count(), 1);
    assert_eq!(url.matches("requiredtags%5B%5D=Addon").count(), 1);
    assert!(url.contains("requiredtags%5B%5D=Wire+Mod"));
    assert!(url.contains("requiredtags%5B%5D=weapon"));
    assert_eq!(url.matches("requiredtags%5B%5D=").count(), 4);
    assert!(!url.to_ascii_lowercase().contains("requiredtags%5b%5d=all"));

    // Tag-only default roundtrip still works with empty tags.
    let minimal = WorkshopBrowseQuery {
        tag: Some("Addon".into()),
        ..Default::default()
    };
    let url = build_workshop_browse_url(&minimal).unwrap();
    assert_eq!(url.matches("requiredtags%5B%5D=Addon").count(), 1);
}

#[tokio::test]
async fn ipc_discovery_file_and_ui_focus_and_workshop_list_gate() {
    let dir = tempdir().unwrap();
    let discovery_file = dir
        .path()
        .join("nested")
        .join(IPC_DISCOVERY_FILE_NAME);
    let calls = Arc::new(std::sync::Mutex::new(Vec::<UiFocusRequest>::new()));
    let calls_clone = calls.clone();

    let default_path = default_ipc_discovery_path();
    assert_eq!(
        default_path.file_name().and_then(|name| name.to_str()),
        Some(IPC_DISCOVERY_FILE_NAME)
    );
    assert_eq!(
        default_path
            .parent()
            .and_then(|parent| parent.file_name())
            .and_then(|name| name.to_str()),
        Some("org.opengmod.tools")
    );

    let svc = SteamService::with_backends(
        Arc::new(MockAuthBackend {
            require_guard: false,
            owns_gmod: Some(true),
        }),
        Arc::new(MemoryTokenStorage::new()),
        Arc::new(MockWorkshopBackend { fail_with: None }),
        Arc::new(MockServerBackend),
        build_http_client().unwrap(),
    )
    .unwrap();

    let handle = start_ipc_server_with_options(
        svc.clone(),
        IpcConfig::loopback_ephemeral(),
        IpcServerOptions {
            discovery_file: Some(discovery_file.clone()),
            focus_callback: Some(Arc::new(move |request: UiFocusRequest| {
                calls_clone.lock().unwrap().push(request);
            })),
            activity_window_secs: Some(60),
        },
    )
    .await
    .unwrap();

    assert_eq!(handle.discovery_file_path(), discovery_file);
    let contents = std::fs::read_to_string(&discovery_file).unwrap();
    let parsed: IpcDiscoveryFile = serde_json::from_str(&contents).unwrap();
    assert_eq!(parsed.version, 1);
    assert_eq!(parsed.pid, std::process::id());
    assert!(parsed.url.starts_with("http://127.0.0.1:"));
    assert!(!parsed.vac_supported);
    assert!(!parsed.token.is_empty());
    assert_eq!(parsed.token, handle.bearer_token());

    let addr = handle.addr();
    let token = handle.bearer_token().to_owned();

    // Missing Bearer token is rejected on the new endpoints.
    let (status, _) = send_raw_http(addr, "POST", "/v1/ui/focus", None, Some("{}")).await;
    assert_eq!(status, 401);
    let (status, _) = send_raw_http(addr, "GET", "/v1/workshop/list", None, None).await;
    assert_eq!(status, 401);
    let (status, _) = send_raw_http(addr, "GET", "/v1/ui/focus", Some(&token), None).await;
    assert_eq!(status, 405);
    let (status, _) = send_raw_http(addr, "POST", "/v1/workshop/list", Some(&token), None).await;
    assert_eq!(status, 405);

    // Valid focus request triggers callback and echoes normalized data.
    let (status, body) = send_raw_http(
        addr,
        "POST",
        "/v1/ui/focus",
        Some(&token),
        Some(r#"{"tab":"workshop","workshop_id":104691717}"#),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["ok"], true);
    assert_eq!(body["data"]["delivered"], true);
    assert_eq!(body["data"]["tab"], "workshop");
    assert_eq!(body["data"]["workshop_id"], "104691717");

    // String workshop_id with surrounding whitespace, and empty body.
    let (status, body) = send_raw_http(
        addr,
        "POST",
        "/v1/ui/focus",
        Some(&token),
        Some(r#"{"tab":"launch","workshop_id":" 42 "}"#),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["data"]["workshop_id"], "42");

    let (status, body) =
        send_raw_http(addr, "POST", "/v1/ui/focus", Some(&token), None).await;
    assert_eq!(status, 200);
    assert_eq!(body["data"]["delivered"], true);
    assert_eq!(body["data"]["tab"], serde_json::Value::Null);
    assert_eq!(body["data"]["workshop_id"], serde_json::Value::Null);

    let recorded = calls.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            UiFocusRequest {
                tab: Some("workshop".into()),
                workshop_id: Some("104691717".into()),
            },
            UiFocusRequest {
                tab: Some("launch".into()),
                workshop_id: Some("42".into()),
            },
            UiFocusRequest::default(),
        ]
    );

    // Invalid tab / workshop_id / JSON body are rejected with invalid_input.
    for payload in [
        r#"{"tab":"evil"}"#,
        r#"{"workshop_id":0}"#,
        r#"{"workshop_id":-5}"#,
        r#"{"workshop_id":"abc"}"#,
        r#"{"workshop_id":1.5}"#,
        r#"{"workshop_id":true}"#,
        "not json",
    ] {
        let (status, body) =
            send_raw_http(addr, "POST", "/v1/ui/focus", Some(&token), Some(payload)).await;
        assert_eq!(status, 400, "expected 400 for payload {payload}");
        assert_eq!(body["error"]["code"], "invalid_input");
    }
    assert_eq!(calls.lock().unwrap().len(), 3);

    // Invalid list parameters are rejected with 400 before any network work,
    // even when logged out (workshop list is public read-only behind Bearer auth).
    for (query, _label) in [
        ("type=bogus", "type"),
        ("page=0", "page zero"),
        ("page=abc", "page invalid"),
        ("offset=-1", "offset negative"),
        ("offset=abc", "offset invalid"),
        ("days=0", "days zero"),
        ("days=abc", "days invalid"),
    ] {
        let path = format!("/v1/workshop/list?{query}");
        let (status, body) = send_raw_http(addr, "GET", &path, Some(&token), None).await;
        assert_eq!(status, 400, "expected 400 for {path}");
        assert_eq!(body["error"]["code"], "invalid_input");
    }

    handle.shutdown().await;
    assert!(!discovery_file.exists());
}

#[tokio::test]
async fn ipc_activity_tracking_records_focus_and_ignores_health() {
    let dir = tempdir().unwrap();
    let discovery_file = dir.path().join(IPC_DISCOVERY_FILE_NAME);

    let svc = SteamService::with_backends(
        Arc::new(MockAuthBackend {
            require_guard: false,
            owns_gmod: Some(true),
        }),
        Arc::new(MemoryTokenStorage::new()),
        Arc::new(MockWorkshopBackend { fail_with: None }),
        Arc::new(MockServerBackend),
        build_http_client().unwrap(),
    )
    .unwrap();

    let handle = start_ipc_server_with_options(
        svc,
        IpcConfig::loopback_ephemeral(),
        IpcServerOptions {
            discovery_file: Some(discovery_file.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let addr = handle.addr();
    let token = handle.bearer_token().to_owned();

    let initial = handle.activity();
    assert_eq!(initial.request_count, 0);
    assert!(!initial.connected);
    assert_eq!(initial.last_seen_unix_ms, None);
    assert_eq!(initial.client_user_agent, None);

    // Health probe is not counted as game activity.
    let (status, _) = send_raw_http(addr, "GET", "/v1/health", None, None).await;
    assert_eq!(status, 200);
    // Unauthorized requests are not counted.
    let (status, _) = send_raw_http(addr, "GET", "/v1/status", Some("wrong"), None).await;
    assert_eq!(status, 401);

    let after_ignored = handle.activity();
    assert_eq!(after_ignored.request_count, 0);
    assert!(!after_ignored.connected);
    assert_eq!(after_ignored.last_seen_unix_ms, None);

    // Authenticated UI focus request counts as game IPC activity.
    let (status, _) =
        send_raw_http(addr, "POST", "/v1/ui/focus", Some(&token), Some("{}")).await;
    assert_eq!(status, 200);
    let after_focus = handle.activity();
    assert_eq!(after_focus.request_count, 1);
    assert!(after_focus.connected);
    assert!(after_focus.last_seen_unix_ms.is_some());

    // Authenticated status request is also recorded and updates user-agent.
    let (status, _) = send_raw_http_with_user_agent(
        addr,
        "GET",
        "/v1/status",
        Some(&token),
        None,
        Some("OpenGMod-Game/1.0"),
    )
    .await;
    assert_eq!(status, 200);
    let after_status = handle.activity();
    assert_eq!(after_status.request_count, 2);
    assert!(after_status.connected);
    assert!(after_status.last_seen_unix_ms.is_some());
    assert_eq!(
        after_status.client_user_agent.as_deref(),
        Some("OpenGMod-Game/1.0")
    );

    let (status, _) = send_raw_http(addr, "GET", "/v1/workshop/tasks", Some(&token), None).await;
    assert_eq!(status, 200);
    let after_tasks = handle.activity();
    assert_eq!(after_tasks.request_count, 3);
    assert!(after_tasks.connected);
    assert_eq!(after_tasks.client_user_agent, None);

    handle.shutdown().await;
    assert!(!discovery_file.exists());
}

#[tokio::test]
async fn ipc_discovery_file_removed_when_handle_is_dropped() {
    let dir = tempdir().unwrap();
    let discovery_file = dir.path().join(IPC_DISCOVERY_FILE_NAME);

    let svc = SteamService::with_backends(
        Arc::new(MockAuthBackend {
            require_guard: false,
            owns_gmod: Some(true),
        }),
        Arc::new(MemoryTokenStorage::new()),
        Arc::new(MockWorkshopBackend { fail_with: None }),
        Arc::new(MockServerBackend),
        build_http_client().unwrap(),
    )
    .unwrap();

    let handle = start_ipc_server_with_options(
        svc,
        IpcConfig::loopback_ephemeral(),
        IpcServerOptions {
            discovery_file: Some(discovery_file.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(discovery_file.is_file());
    drop(handle);
    assert!(!discovery_file.exists());
}

#[tokio::test]
async fn ipc_discovery_file_preserves_foreign_owner() {
    let dir = tempdir().unwrap();
    let discovery_file = dir.path().join(IPC_DISCOVERY_FILE_NAME);
    std::fs::write(
        &discovery_file,
        serde_json::json!({
            "version": 1,
            "pid": std::process::id() + 12345,
            "url": "http://127.0.0.1:1",
            "token": "someone-elses-token",
            "vac_supported": false,
        })
        .to_string(),
    )
    .unwrap();

    let svc = SteamService::with_backends(
        Arc::new(MockAuthBackend {
            require_guard: false,
            owns_gmod: Some(true),
        }),
        Arc::new(MemoryTokenStorage::new()),
        Arc::new(MockWorkshopBackend { fail_with: None }),
        Arc::new(MockServerBackend),
        build_http_client().unwrap(),
    )
    .unwrap();

    let handle = start_ipc_server_with_options(
        svc,
        IpcConfig::loopback_ephemeral(),
        IpcServerOptions {
            discovery_file: Some(discovery_file.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // Startup overwrites with our own discovery document.
    let parsed: IpcDiscoveryFile =
        serde_json::from_str(&std::fs::read_to_string(&discovery_file).unwrap()).unwrap();
    assert_eq!(parsed.token, handle.bearer_token());

    // Replace with a foreign owner document before shutdown; it must not be deleted.
    std::fs::write(
        &discovery_file,
        serde_json::json!({
            "version": 1,
            "pid": std::process::id() + 54321,
            "url": "http://127.0.0.1:1",
            "token": "someone-elses-token",
            "vac_supported": false,
        })
        .to_string(),
    )
    .unwrap();
    handle.shutdown().await;
    assert!(discovery_file.exists());
    let _ = std::fs::remove_file(&discovery_file);
}

#[test]
fn proxy_url_normalization_redaction_and_client_build() {
    use opengmod_steam::{
        build_http_client_with_proxy, normalize_proxy_url, redact_proxy_url, ProxyConfig,
        ProxyMode,
    };

    assert_eq!(
        normalize_proxy_url("127.0.0.1:7897").unwrap(),
        "http://127.0.0.1:7897"
    );
    assert_eq!(
        normalize_proxy_url("  HTTP://127.0.0.1:7897/ ").unwrap(),
        "http://127.0.0.1:7897"
    );
    assert_eq!(
        normalize_proxy_url("https://proxy.example.com:8443").unwrap(),
        "https://proxy.example.com:8443"
    );
    assert_eq!(
        normalize_proxy_url("[::1]:7897").unwrap(),
        "http://[::1]:7897"
    );
    assert!(matches!(
        normalize_proxy_url("socks5://127.0.0.1:1080"),
        Err(SteamError::Unsupported(_))
    ));
    assert!(matches!(
        normalize_proxy_url("ftp://127.0.0.1:21"),
        Err(SteamError::Unsupported(_))
    ));
    assert!(normalize_proxy_url("").is_err());
    assert!(normalize_proxy_url("127.0.0.1:99999").is_err());
    assert!(normalize_proxy_url("127.0.0.1:0").is_err());
    assert!(normalize_proxy_url("http://has space:7897").is_err());

    assert_eq!(
        redact_proxy_url("http://alice:supersecret@127.0.0.1:7897"),
        "http://127.0.0.1:7897"
    );
    assert_eq!(
        redact_proxy_url("https://127.0.0.1:7897/path"),
        "https://127.0.0.1:7897/path"
    );

    assert!(build_http_client_with_proxy(
        &ProxyConfig {
            mode: ProxyMode::Direct,
            url: None,
        },
        None,
    )
    .is_ok());

    assert!(build_http_client_with_proxy(
        &ProxyConfig {
            mode: ProxyMode::Custom,
            url: Some("127.0.0.1:7897".into()),
        },
        None,
    )
    .is_ok());

    assert!(build_http_client_with_proxy(
        &ProxyConfig {
            mode: ProxyMode::System,
            url: None,
        },
        Some("http://127.0.0.1:7897"),
    )
    .is_ok());

    let svc = SteamService::new().unwrap();
    let eff = svc
        .set_proxy_config(
            &ProxyConfig {
                mode: ProxyMode::Custom,
                url: Some("http://user:pw@127.0.0.1:7897".into()),
            },
            None,
        )
        .unwrap();
    assert_eq!(eff.as_deref(), Some("http://127.0.0.1:7897"));
    assert_eq!(
        svc.effective_proxy().as_deref(),
        Some("http://127.0.0.1:7897")
    );
    assert!(svc.logs().iter().all(|e| !e.message.contains("supersecret") && !e.message.contains("user:pw")));

    let direct = svc
        .set_proxy_config(
            &ProxyConfig {
                mode: ProxyMode::Direct,
                url: None,
            },
            Some("http://127.0.0.1:7897"),
        )
        .unwrap();
    assert_eq!(direct, None);
    assert_eq!(svc.effective_proxy(), None);
}

#[test]
fn gzip_workshop_html_decompression_and_size_cap() {
    use std::io::Write;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use opengmod_steam::workshop::decode_maybe_gzip_limited;

    let sample_html = r#"<div class="workshopItem" data-publishedfileid="104691717"><div class="workshopItemTitle">Gzipped Wiremod</div></div>"#;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(sample_html.as_bytes()).unwrap();
    let compressed = encoder.finish().unwrap();

    // Header-indicated gzip.
    let decoded = decode_maybe_gzip_limited(&compressed, Some("gzip"), 4096).unwrap();
    let text = String::from_utf8(decoded).unwrap();
    let parsed = parse_workshop_browse_html(&text, 1, "https://steamcommunity.com/workshop/browse/".into());
    assert_eq!(parsed.items.len(), 1);
    assert_eq!(parsed.items[0].title, "Gzipped Wiremod");

    // Magic-byte fallback without Content-Encoding header.
    let decoded_magic = decode_maybe_gzip_limited(&compressed, None, 4096).unwrap();
    assert_eq!(String::from_utf8(decoded_magic).unwrap(), sample_html);

    // Uncompressed passthrough.
    let plain = decode_maybe_gzip_limited(sample_html.as_bytes(), None, 4096).unwrap();
    assert_eq!(String::from_utf8(plain).unwrap(), sample_html);

    // Bounded size cap rejects oversized decompressed payloads (gzip bomb guard).
    assert!(decode_maybe_gzip_limited(&compressed, Some("gzip"), 16).is_err());
}

#[test]
fn parses_valve_ssr_data_workshop_browse_fixture() {
    let query_data = serde_json::json!({
        "queries": [
            {
                "queryKey": ["PlayerLinkDetails", "76561198080863589"],
                "state": {
                    "data": {
                        "public_data": {
                            "persona_name": "TacticalDev",
                            "profile_url": "tacticaldev"
                        }
                    }
                }
            },
            {
                "queryKey": ["PlayerLinkDetails", "76561198000000002"],
                "state": {
                    "data": {
                        "public_data": {
                            "persona_name": "SteamIdOnlyAuthor",
                            "profile_url": ""
                        }
                    }
                }
            },
            {
                "queryKey": ["workshop_browse", { "appid": 4000 }],
                "state": {
                    "data": {
                        "current_page": 2,
                        "total_pages": 67248,
                        "total_count": 2017424,
                        "results": [
                            {
                                "publishedfileid": "3859014059",
                                "title": "Realistic X26 Stungun SWEP",
                                "creator": "76561198080863589",
                                "preview_url": "https://images.steamusercontent.com/ugc/999/111/?imw=268",
                                "star_rating": 5
                            },
                            {
                                "publishedfileid": "3859014060",
                                "title": "Unrated &amp; Plain <b>Addon</b>",
                                "creator": "76561198000000002",
                                "preview_url": "http://insecure.example.com/bad.jpg",
                                "star_rating": 0
                            },
                            {
                                "publishedfileid": "3859014061",
                                "title": "Unknown Creator Item",
                                "creator": "76561198999999999",
                                "preview_url": null,
                                "star_rating": 3
                            },
                            {
                                "publishedfileid": "3859014059",
                                "title": "Duplicate",
                                "creator": "76561198080863589",
                                "star_rating": 1
                            }
                        ]
                    }
                }
            }
        ]
    });

    let outer = serde_json::json!({
        "renderContext": {
            "queryData": serde_json::to_string(&query_data).unwrap()
        }
    });
    let html = format!(
        r#"<!doctype html><html><body><div id="root"></div><script type="application/json" id="valve-ssr-data">{}</script></body></html>"#,
        serde_json::to_string(&outer).unwrap()
    );

    let res = parse_workshop_browse_html(
        &html,
        1,
        "https://steamcommunity.com/workshop/browse/?appid=4000&p=2".into(),
    );
    assert_eq!(res.page, 2);
    assert_eq!(res.total_pages, Some(67248));
    assert_eq!(res.total_items, Some(2017424));
    assert_eq!(res.items.len(), 3);

    assert_eq!(res.items[0].id, 3859014059);
    assert_eq!(res.items[0].title, "Realistic X26 Stungun SWEP");
    assert_eq!(res.items[0].author, "TacticalDev");
    assert_eq!(
        res.items[0].author_url.as_deref(),
        Some("https://steamcommunity.com/id/tacticaldev/myworkshopfiles/?appid=4000")
    );
    assert_eq!(
        res.items[0].preview_url.as_deref(),
        Some("https://images.steamusercontent.com/ugc/999/111/?imw=268")
    );
    assert_eq!(res.items[0].rating_stars, Some(5));

    assert_eq!(res.items[1].title, "Unrated & Plain Addon");
    assert_eq!(res.items[1].author, "SteamIdOnlyAuthor");
    assert_eq!(
        res.items[1].author_url.as_deref(),
        Some("https://steamcommunity.com/profiles/76561198000000002/myworkshopfiles/?appid=4000")
    );
    assert_eq!(res.items[1].preview_url, None);
    assert_eq!(res.items[1].rating_stars, None);

    assert_eq!(res.items[2].author, "76561198999999999");
    assert_eq!(res.items[2].rating_stars, Some(3));
}

#[test]
fn validates_steam_image_hosts_and_magic_bytes() {
    use opengmod_steam::{detect_image_content_type, validate_steam_image_url};

    assert!(validate_steam_image_url("https://images.steamusercontent.com/ugc/123/456/").is_some());
    assert!(validate_steam_image_url("https://steamuserimages-a.akamaihd.net/ugc/1/2/").is_some());
    assert!(validate_steam_image_url("http://images.steamusercontent.com/ugc/1/2/").is_none());
    assert!(validate_steam_image_url("https://evil.example.com/images.steamusercontent.com").is_none());
    assert!(validate_steam_image_url("https://user@images.steamusercontent.com/ugc/1/2/").is_none());

    assert_eq!(
        detect_image_content_type(&[0xFF, 0xD8, 0xFF, 0xE0], None),
        Some("image/jpeg")
    );
    assert_eq!(
        detect_image_content_type(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A], None),
        Some("image/png")
    );
    assert_eq!(
        detect_image_content_type(b"RIFF\x00\x00\x00\x00WEBP", None),
        Some("image/webp")
    );
    assert_eq!(detect_image_content_type(b"GIF89a", None), Some("image/gif"));
    assert_eq!(detect_image_content_type(b"not an image", Some("text/html")), None);
}

#[test]
fn parses_batch_published_file_details() {
    use opengmod_steam::parse_published_file_details_batch_json;

    let sample = serde_json::json!({
        "response": {
            "publishedfiledetails": [
                {
                    "result": 1,
                    "publishedfileid": "104691717",
                    "title": "Wiremod",
                    "file_size": "123"
                },
                {
                    "result": 9,
                    "publishedfileid": "999999"
                },
                {
                    "result": 1,
                    "publishedfileid": "2840031720",
                    "title": "Map Pack",
                    "file_size": 456
                }
            ]
        }
    });
    let items = parse_published_file_details_batch_json(&sample);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].published_file_id, 104691717);
    assert_eq!(items[1].published_file_id, 2840031720);
}

#[tokio::test]
async fn ipc_preview_endpoint_requires_bearer_and_validates_id() {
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

    let handle = start_ipc_server(svc, IpcConfig::loopback_ephemeral())
        .await
        .unwrap();
    let addr = handle.addr();
    let token = handle.bearer_token().to_owned();

    // Missing Bearer token -> 401.
    let (status, _) = send_raw_http(addr, "GET", "/v1/workshop/preview/123", None, None).await;
    assert_eq!(status, 401);

    // Wrong method -> 405.
    let (status, _) =
        send_raw_http(addr, "POST", "/v1/workshop/preview/123", Some(&token), None).await;
    assert_eq!(status, 405);

    // Public read-only (no login required), validates ID -> 400.
    let (status, body) =
        send_raw_http(addr, "GET", "/v1/workshop/preview/0", Some(&token), None).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "invalid_input");

    let (status, body) =
        send_raw_http(addr, "GET", "/v1/workshop/preview/abc", Some(&token), None).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "invalid_input");

    handle.shutdown().await;
}

#[test]
fn dynamic_system_proxy_refresh_and_error_chain() {
    use opengmod_steam::{format_error_chain, ProxyConfig, ProxyMode, SharedHttpClient};
    use std::sync::Mutex;

    // Nested error chain formatting exposes root causes clearly.
    #[derive(Debug)]
    struct Outer(std::io::Error);
    impl std::fmt::Display for Outer {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("error sending request")
        }
    }
    impl std::error::Error for Outer {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }
    let chained = format_error_chain(&Outer(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "connect timed out",
    )));
    assert_eq!(chained, "error sending request: connect timed out");

    // Dynamic system proxy provider updates client automatically when toggled.
    let current = Arc::new(Mutex::new(None::<String>));
    let provider_state = current.clone();
    let svc = SteamService::new().unwrap();
    svc.set_system_proxy_provider(Arc::new(move || provider_state.lock().unwrap().clone()));
    assert_eq!(svc.effective_proxy(), None);

    // Simulate user enabling Windows proxy with credentials (must be redacted in logs/label).
    *current.lock().unwrap() = Some("http://user:secret@127.0.0.1:7897".into());
    let shared = SharedHttpClient::new(build_http_client().unwrap(), None);
    let p_state = current.clone();
    shared.set_system_proxy_provider(Arc::new(move || p_state.lock().unwrap().clone()));
    assert_eq!(
        shared.effective_proxy().as_deref(),
        Some("http://127.0.0.1:7897")
    );

    // Custom mode ignores OS proxy changes until switched back to System.
    shared
        .set_config(
            &ProxyConfig {
                mode: ProxyMode::Custom,
                url: Some("http://127.0.0.1:8888".into()),
            },
            None,
        )
        .unwrap();
    *current.lock().unwrap() = Some("http://127.0.0.1:9999".into());
    assert_eq!(
        shared.effective_proxy().as_deref(),
        Some("http://127.0.0.1:8888")
    );

    // Switching back to System picks up the latest provider value immediately.
    shared
        .set_config(
            &ProxyConfig {
                mode: ProxyMode::System,
                url: None,
            },
            current.lock().unwrap().as_deref(),
        )
        .unwrap();
    assert_eq!(
        shared.effective_proxy().as_deref(),
        Some("http://127.0.0.1:9999")
    );

    assert!(svc
        .logs()
        .iter()
        .all(|e| !e.message.contains("secret") && !e.message.contains("user:")));
}

#[test]
fn download_queue_cancel_immutability_remove_clear_and_retry() {
    let queue = DownloadQueue::new();
    let (t1, cancel_rx1) = queue.enqueue(101, Some("One".into()), PathBuf::from("out/101"));
    let (t2, _cancel_rx2) = queue.enqueue(102, Some("Two".into()), PathBuf::from("out/102"));
    let (t3, _cancel_rx3) = queue.enqueue(103, Some("Three".into()), PathBuf::from("out/103"));

    // Cancelling t1 locks it against subsequent Downloading/Completed/Failed updates.
    queue.update_progress(&t1.task_id, 25, 100);
    let cancelled = queue.cancel(&t1.task_id).unwrap();
    assert_eq!(cancelled.status, DownloadStatus::Cancelled);
    assert!(*cancel_rx1.borrow());
    queue.update_progress(&t1.task_id, 99, 100);
    queue.mark_completed(&t1.task_id, PathBuf::from("out/101"));
    queue.mark_failed(&t1.task_id, "late failure".into());
    let still_cancelled = queue.get(&t1.task_id).unwrap();
    assert_eq!(still_cancelled.status, DownloadStatus::Cancelled);
    assert_eq!(still_cancelled.bytes_downloaded, 25);
    assert_eq!(still_cancelled.total_bytes, 100);

    // Mark t2 completed; leave t3 queued.
    queue.mark_completed(&t2.task_id, PathBuf::from("out/102"));
    assert_eq!(queue.len(), 3);

    // clear_finished removes t1 (Cancelled) and t2 (Completed), keeping active t3 (Queued).
    assert_eq!(queue.clear_finished(), 2);
    assert_eq!(queue.len(), 1);
    assert!(queue.get(&t3.task_id).is_some());

    // remove cancels active t3 and deletes it from the queue.
    let removed = queue.remove(&t3.task_id).unwrap();
    assert_eq!(removed.status, DownloadStatus::Cancelled);
    assert_eq!(queue.len(), 0);
    assert!(queue.remove("missing").is_err());

    // SteamService::retry_download checks login gate and state restrictions.
    let svc = SteamService::new().unwrap();
    assert!(matches!(
        svc.retry_download("missing"),
        Err(SteamError::LoginRequired)
    ));
    svc.auth_gate().set_state(AuthState::LoggedIn(AccountSession::new(
        VALID_STEAMID64,
        "alice",
        "Alice",
        None,
        Some(true),
    )));
    let (active, _) = svc
        .workshop()
        .queue()
        .enqueue(200, Some("Active".into()), PathBuf::from("out/200"));
    assert!(matches!(
        svc.retry_download(&active.task_id),
        Err(SteamError::InvalidState(_))
    ));
    let _ = svc.cancel_download(&active.task_id).unwrap();
    let retried = svc.retry_download(&active.task_id).unwrap();
    assert_ne!(retried.task_id, active.task_id);
    assert_eq!(retried.workshop_id, 200);
    assert_eq!(retried.title.as_deref(), Some("Active"));
    assert!(svc.workshop().queue().get(&active.task_id).is_none());
    let _ = svc.remove_download(&retried.task_id).unwrap();
}
