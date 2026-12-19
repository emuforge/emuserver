//! End-to-end integration test exercising `frontend::server_client::ServerClient` against the
//! real `emuserver` binary in an isolated temporary directory.

use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use frontend::server_client::ServerClient;

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let path = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ServerGuard(Child);

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

fn wait_for_server(client: &ServerClient) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if client.me().is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    panic!("emuserver did not become ready in time");
}

#[test]
fn server_client_roundtrip_against_live_emuserver() {
    let tmp = TempDir::new("emuserver-e2e");
    let data_dir = tmp.0.join("data");
    let roms_dir = tmp.0.join("roms");
    let nes_dir = roms_dir.join("nes");
    let cores_dir = tmp.0.join("cores");
    let web_dir = tmp.0.join("web");
    fs::create_dir_all(&nes_dir).unwrap();
    fs::create_dir_all(&cores_dir).unwrap();
    fs::create_dir_all(&web_dir).unwrap();
    fs::write(web_dir.join("index.html"), "<!doctype html>").unwrap();

    // Create a synthetic 256 KB ROM so range reads cross multiple blocks.
    let mut rom_bytes = vec![0u8; 256 * 1024];
    for (i, b) in rom_bytes.iter_mut().enumerate() {
        *b = ((i * 31 + 17) & 0xff) as u8;
    }
    rom_bytes[0..4].copy_from_slice(b"NES\x1a");
    fs::write(nes_dir.join("TestGame.nes"), &rom_bytes).unwrap();

    // Create a fake .wasm core file so list_cores sees one.
    fs::write(cores_dir.join("nesemu.wasm"), b"\0asm\x01\0\0\0").unwrap();

    let port = free_port();
    let base_url = format!("http://127.0.0.1:{port}");
    let child = Command::new(env!("CARGO_BIN_EXE_emuserver"))
        .env("EMUSERVER_BIND", format!("127.0.0.1:{port}"))
        .env("EMUSERVER_DATA_DIR", &data_dir)
        .env("EMUSERVER_ROMS_DIR", &roms_dir)
        .env("EMUSERVER_CORES_DIR", &cores_dir)
        .env("EMUSERVER_WEB_DIR", &web_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn emuserver");
    let _guard = ServerGuard(child);

    // Wait for root_key file to appear.
    let key_path = data_dir.join("root_key");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !key_path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let root_key = fs::read_to_string(&key_path).expect("read root_key").trim().to_owned();

    let admin = ServerClient::new(&base_url, &root_key);
    wait_for_server(&admin);

    // 1. Auth + server info.
    let me = admin.me().expect("me");
    assert!(me.authenticated);
    assert!(me.is_admin);

    let info = admin.server_info().expect("server_info");
    assert!(info.is_admin);
    assert_eq!(info.games, 1);
    assert_eq!(info.cores, 1);

    // 2. Cores + games + rescan.
    let cores = admin.list_cores().expect("list_cores");
    assert_eq!(cores.len(), 1);
    assert_eq!(cores[0].id, "nesemu");

    let games = admin.list_games().expect("list_games");
    assert_eq!(games.len(), 1);
    let game = &games[0];
    assert_eq!(game.system, "nes");
    assert!(game.has_core);
    assert_eq!(admin.rescan().expect("rescan"), 1);

    // 3. Full ROM streaming download + Range 206 read.
    let dl_path = tmp.0.join("dl.nes");
    let written = admin.download_rom(&game.id, &dl_path).expect("download_rom");
    assert_eq!(written as usize, rom_bytes.len());
    assert_eq!(fs::read(&dl_path).unwrap(), rom_bytes);

    let slice = admin.fetch_rom_range(&game.id, 65530, 128).expect("fetch_rom_range");
    assert_eq!(slice.as_slice(), &rom_bytes[65530..65530 + 128]);

    // 3b. RangeReader<HttpRangeSource> streams & caches exact bytes over HTTP 206.
    {
        use std::io::{Read, Seek, SeekFrom};
        use frontend::range_reader::{HttpRangeSource, RangeReader};
        let src = HttpRangeSource::new(admin.clone(), &game.id, game.size);
        let mut rr = RangeReader::with_config(src, 32 * 1024, 3, 1);
        rr.seek(SeekFrom::Start(128 * 1024 - 17)).unwrap();
        let mut win = vec![0u8; 4096];
        rr.read_exact(&mut win).unwrap();
        assert_eq!(win.as_slice(), &rom_bytes[128 * 1024 - 17..128 * 1024 - 17 + 4096]);
        rr.seek(SeekFrom::Start(0)).unwrap();
        let mut head = [0u8; 4];
        rr.read_exact(&mut head).unwrap();
        assert_eq!(&head, b"NES\x1a");
        let stats = rr.stats();
        assert!(stats.cache_misses >= 2);
        assert!(stats.cached_blocks <= 3);
    }

    // 4. Settings + hotkeys roundtrip.
    admin.put_settings("volume = 72\n").expect("put_settings");
    assert_eq!(admin.get_settings().expect("get_settings"), "volume = 72\n");
    admin.put_hotkeys("key_save_state = F5\n").expect("put_hotkeys");
    assert_eq!(admin.get_hotkeys().expect("get_hotkeys"), "key_save_state = F5\n");
    let cs = serde_json::json!({ "model": "gbc", "palette": "dmg" });
    admin.put_core_settings("gbemu", &cs).expect("put_core_settings");
    assert_eq!(admin.get_core_settings("gbemu").expect("get_core_settings"), cs);

    // 5. Saves (initially none -> Ok(None)) + upload + list + latest + delete.
    assert_eq!(admin.latest_save(&game.id, "state").expect("latest empty"), None);
    let saved = admin.upload_save(&game.id, "state", "slot-0", b"STATE_V1").expect("upload_save");
    assert_eq!(saved.kind, "state");
    assert_eq!(saved.note, "slot-0");
    assert_eq!(admin.latest_save(&game.id, "state").expect("latest").as_deref(), Some(&b"STATE_V1"[..]));
    let saves = admin.list_saves(&game.id).expect("list_saves");
    assert_eq!(saves.len(), 1);
    admin.delete_save(&game.id, saved.id).expect("delete_save");
    assert!(admin.list_saves(&game.id).expect("list_saves after delete").is_empty());

    // 6. Play history.
    admin.record_play(&game.id).expect("record_play");
    let games_after = admin.list_games().expect("list_games after play");
    assert_eq!(games_after[0].plays, 1);

    // 7. Profiles + scoped QR pairing key + profile isolation + RBAC.
    let guest_prof = admin.create_profile("Guest").expect("create_profile");
    let created_key = admin
        .create_key("Living Room", Some(&guest_prof.id), Some(7))
        .expect("create_key");
    let (guest, spec) = ServerClient::from_pairing(&created_key.pairing_string).expect("from_pairing");
    assert_eq!(spec.key, created_key.key);
    let guest_me = guest.me().expect("guest me");
    assert!(guest_me.authenticated);
    assert!(!guest_me.is_admin);
    assert_eq!(guest_me.profile_id.as_deref(), Some(guest_prof.id.as_str()));

    // Guest sees isolated settings + core settings and cannot mutate admin resources.
    assert_ne!(guest.get_settings().expect("guest settings"), "volume = 72\n");
    assert_eq!(guest.get_core_settings("gbemu").expect("guest core settings"), serde_json::json!({}));
    assert!(guest.create_profile("Nope").is_err());

    // Revoke key + verify rejected (me returns authenticated:false, protected endpoints 401) + delete profile.
    // Also verify Phase 4 streaming capability and session lease lifecycle + RBAC isolation.
    let caps = admin.stream_capabilities().expect("stream_capabilities");
    assert!(caps.backend.contains("selkies-rtc"));
    assert!(caps.video_codecs.iter().any(|c| c == "h264"));
    let sess = admin
        .create_stream_session(&game.id, Some("vp9"), Some(1280), Some(720), Some(60))
        .expect("create_stream_session");
    assert_eq!(sess.video_codec, "vp9");
    assert!(guest.close_stream_session(&sess.id).is_err());
    assert!(guest.list_stream_sessions().expect("guest sessions").is_empty());
    assert_eq!(admin.list_stream_sessions().expect("admin sessions").len(), 1);
    admin.close_stream_session(&sess.id).expect("close_stream_session");
    assert!(admin.list_stream_sessions().expect("admin sessions empty").is_empty());

    let key_id = created_key.info.expect("created key info").id;
    admin.revoke_key(&key_id).expect("revoke_key");
    assert!(!guest.me().expect("guest me after revoke").authenticated);
    assert!(guest.list_games().is_err());
    admin.delete_profile(&guest_prof.id).expect("delete_profile");
}
