//! End-to-end integration test exercising `frontend::server_client::ServerClient` against the
//! real `emuserver` binary in an isolated temporary directory.

mod common;

use std::fs;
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

    let port = common::free_port();
    let base_url = format!("http://127.0.0.1:{port}");
    let child = Command::new(env!("CARGO_BIN_EXE_emuserver"))
        .env("EMUSERVER_BIND", format!("127.0.0.1:{port}"))
        .env("EMUSERVER_CORE_DOWNLOADS", "off")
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
    assert_eq!(info.cores, 1);

    // 2. Cores + games + rescan.
    let cores = admin.list_cores().expect("list_cores");
    assert_eq!(cores.len(), 1);
    assert_eq!(cores[0].id, "nesemu");

    // The folders are listed while the server answers already.
    assert_eq!(admin.rescan().expect("rescan").total, 1);
    let deadline = Instant::now() + Duration::from_secs(10);
    let games = loop {
        let games = admin.list_games().expect("list_games");
        if games.iter().all(|g| g.game.is_some()) || Instant::now() > deadline {
            break games;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(games.len(), 1);
    assert!(games[0].game.is_some(), "the server identifies its games");
    let game = &games[0];
    assert_eq!(game.system, "nes");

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
    assert!(guest.create_profile("Nope").is_err());

    // Revoke key + verify rejected (me returns authenticated:false, protected endpoints 401) + delete profile.
    let key_id = created_key.info.expect("created key info").id;
    admin.revoke_key(&key_id).expect("revoke_key");
    assert!(!guest.me().expect("guest me after revoke").authenticated);
    assert!(guest.list_games().is_err());
    admin.delete_profile(&guest_prof.id).expect("delete_profile");
}

fn openssl(args: &[&str], at: &std::path::Path) {
    let made = Command::new("openssl").args(args).current_dir(at).output().expect("openssl");
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
}

/// Makes a certificate that nobody vouches for.
fn own_certificate(at: &std::path::Path) {
    let args = "req -x509 -newkey rsa:2048 -nodes -days 9 -subj /CN=emuserver -keyout cert.key -out cert.pem";
    openssl(&args.split(' ').collect::<Vec<_>>(), at);
}

/// Makes it one of X.509 version 1, which many guides and older tools make: without the version and
/// without extensions.
fn of_version_1(at: &std::path::Path) {
    fn value(der: &[u8]) -> (&[u8], &[u8]) {
        let (head, len) = match der[1] {
            0x81 => (3, usize::from(der[2])),
            0x82 => (4, usize::from(der[2]) << 8 | usize::from(der[3])),
            short => (2, usize::from(short)),
        };
        (&der[head..head + len], &der[head + len..])
    }
    let sequence = |of: &[u8]| [&[0x30, 0x82, (of.len() >> 8) as u8, of.len() as u8], of].concat();
    openssl(&["x509", "-in", "cert.pem", "-outform", "DER", "-out", "cert.der"], at);
    let der = fs::read(at.join("cert.der")).expect("the certificate");
    let (told, signature) = value(value(&der).0);
    let mut kept = Vec::new();
    let mut rest = told;
    while !rest.is_empty() {
        let (_, after) = value(rest);
        if rest[0] & 0xE0 != 0xA0 {
            kept.extend_from_slice(&rest[..rest.len() - after.len()]);
        }
        rest = after;
    }
    fs::write(at.join("cert.der"), sequence(&[&sequence(&kept), signature].concat())).unwrap();
    openssl(&["x509", "-inform", "DER", "-in", "cert.der", "-out", "cert.pem"], at);
}

#[test]
fn a_certificate_of_its_own_is_asked_about_and_then_trusted() {
    use frontend::server_sync::{Failed, pair, sync};
    let tmp = TempDir::new("emuserver-tls");
    let (plain, secure) = (common::free_port(), common::free_port());
    let serve = || {
        let child = Command::new(env!("CARGO_BIN_EXE_emuserver"))
            .env("EMUSERVER_BIND", format!("127.0.0.1:{plain}"))
            .env("EMUSERVER_HTTPS_BIND", format!("127.0.0.1:{secure}"))
            .env("EMUSERVER_CERT", tmp.0.join("cert.pem"))
            .env("EMUSERVER_KEY", tmp.0.join("cert.key"))
            .env("EMUSERVER_CORE_DOWNLOADS", "off")
            .env("EMUSERVER_DATA_DIR", tmp.0.join("data"))
            .env("EMUSERVER_ROMS_DIR", tmp.0.join("roms"))
            .env("EMUSERVER_CORES_DIR", tmp.0.join("cores"))
            .env("EMUSERVER_WEB_DIR", tmp.0.join("web"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the server");
        let guard = ServerGuard(child);
        wait_for_server(&ServerClient::new(&format!("http://127.0.0.1:{plain}"), ""));
        let end = Instant::now() + Duration::from_secs(5);
        while std::net::TcpStream::connect(("127.0.0.1", secure)).is_err() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        guard
    };
    let accepted = |failed: Failed, before: bool| match failed {
        Failed::Certificate { sha256, url, key, changed } => {
            assert_eq!(changed, before);
            format!("{key}@{}", frontend::server_tls::with_certificate(&url, &sha256))
        }
        Failed::Other(e) => panic!("{e}"),
    };

    own_certificate(&tmp.0);
    let first = serve();
    let key = fs::read_to_string(tmp.0.join("data/root_key")).expect("the key");
    let text = format!("{}@https://127.0.0.1:{secure}", key.trim());
    let text = accepted(pair(&text).expect_err("nobody vouches for it"), false);
    let paired = pair(&text).expect("it was accepted");
    assert_eq!(paired.name, format!("127.0.0.1:{secure}"));
    sync(&tmp.0, &paired).expect("the library");
    drop(first);

    // Another one is asked about again, also one that the TLS library itself does not read.
    own_certificate(&tmp.0);
    of_version_1(&tmp.0);
    let _second = serve();
    let text = accepted(sync(&tmp.0, &paired).expect_err("it is another one"), true);
    let paired = pair(&text).expect("it was accepted");
    sync(&tmp.0, &paired).expect("the library");
}

#[test]
fn native_client_webtransport_smoke_test_against_live_emuserver() {
    let tmp = TempDir::new("emuserver-wt-e2e");
    let data_dir = tmp.0.join("data");
    let roms_dir = tmp.0.join("roms");
    let cores_dir = tmp.0.join("cores");
    let web_dir = tmp.0.join("web");
    fs::create_dir_all(&roms_dir).unwrap();
    fs::create_dir_all(&cores_dir).unwrap();
    fs::create_dir_all(&web_dir).unwrap();
    fs::write(web_dir.join("index.html"), "<!doctype html>").unwrap();

    let port = common::free_port();
    let base_url = format!("http://127.0.0.1:{port}");
    let child = Command::new(env!("CARGO_BIN_EXE_emuserver"))
        .env("EMUSERVER_BIND", format!("127.0.0.1:{port}"))
        .env("EMUSERVER_WEBTRANSPORT", "true")
        .env("EMUSERVER_CORE_DOWNLOADS", "off")
        .env("EMUSERVER_DATA_DIR", &data_dir)
        .env("EMUSERVER_ROMS_DIR", &roms_dir)
        .env("EMUSERVER_CORES_DIR", &cores_dir)
        .env("EMUSERVER_WEB_DIR", &web_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn emuserver");
    let _guard = ServerGuard(child);

    let key_path = data_dir.join("root_key");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !key_path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let root_key = fs::read_to_string(&key_path).expect("read root_key").trim().to_owned();
    let client = ServerClient::new(&base_url, &root_key);
    wait_for_server(&client);

    let (_streaming, _cores, webtransport) =
        client.stream_capabilities().expect("stream_capabilities");
    assert!(webtransport, "EMUSERVER_WEBTRANSPORT=true should advertise webtransport");

    frontend::core_settings::set_stream_webtransport_available(false);
    frontend::stream_play::probe_server_async(frontend::stream_play::Address::of(&client));
    let probe_deadline = Instant::now() + Duration::from_secs(5);
    while !frontend::core_settings::stream_webtransport_available()
        && Instant::now() < probe_deadline
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        frontend::core_settings::stream_webtransport_available(),
        "native background UDP smoke test should succeed against live emuserver"
    );
}
