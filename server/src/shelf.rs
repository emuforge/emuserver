//! **The games of the server**: the frontend's own library ([`frontend::library::Library`]) over
//! the server's read-only folders, on a thread of its own. Requests read what it last listed, and
//! never wait for a scan.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use forge_app::standalone::Waker;
use frontend::SYSTEMS;
use frontend::cores::CoreUpdater;
use frontend::identify;
use frontend::library::{Entry, IdKind, Library};
use frontend::meta::link::GameRef;
use frontend::meta::{Game, Version};
use frontend::places;
use sha1::{Digest, Sha1};
use tokio::sync::oneshot;

/// How long the list waits for more of what is being found out, while games are identified.
const GATHER: Duration = Duration::from_secs(1);

/// A list of the games, which does not change.
#[derive(Default)]
pub struct List {
    /// Each game's file, and what the server knows it by.
    pub games: Vec<(String, Entry)>,
    /// How many games are being identified, and how many of them are done.
    pub working: (usize, usize),
    by_file: HashMap<String, usize>,
    by_game: HashMap<(usize, String), usize>,
}

impl List {
    fn of(library: &Library) -> Self {
        let games: Vec<(String, Entry)> = library
            .games
            .iter()
            .map(|entry| (file_id(&entry.path), entry.clone()))
            .collect();
        let by_file = games
            .iter()
            .enumerate()
            .map(|(at, (id, _))| (id.clone(), at))
            .collect();
        let by_game = games
            .iter()
            .enumerate()
            .filter_map(|(at, (_, e))| Some(((e.system, e.identity.as_ref()?.id.clone()), at)))
            .collect();
        Self {
            games,
            working: library.working,
            by_file,
            by_game,
        }
    }

    /// The game whose file has this id.
    pub fn file(&self, id: &str) -> Option<&Entry> {
        self.by_file.get(id).map(|&at| &self.games[at].1)
    }

    /// The emulators that play its games.
    pub fn emulators(&self) -> BTreeSet<String> {
        let systems: BTreeSet<usize> = self.games.iter().map(|(_, game)| game.system).collect();
        systems
            .into_iter()
            .filter_map(|at| SYSTEMS[at].emulator_id().map(str::to_owned))
            .collect()
    }

    /// The games that a front end means, as the metadata worker is asked about them. Only what
    /// the server found out about its own files counts.
    pub fn find(&self, game: &GameRef) -> Option<Game> {
        let system = frontend::system(&game.system)?;
        let versions: Vec<Version> = game
            .ids
            .iter()
            .filter_map(|id| self.by_game.get(&(system, id.clone())))
            .filter_map(|&at| Version::of(&self.games[at].1))
            .collect();
        (!versions.is_empty()).then_some(Game { versions })
    }
}

/// What a person's saves of a game are kept by: what the game is, so that they stay with it when
/// its file is moved or renamed. A file that nothing is known of has only its place, and so has one
/// that only its name speaks for: another version or a hack can have the same name.
pub fn save_key(id: &str, entry: &Entry) -> String {
    let known = entry
        .identity
        .as_ref()
        .filter(|_| entry.id_kind != IdKind::Name);
    let game = known.map_or_else(|| format!("file-{id}"), |i| i.id.clone());
    let safe = |c: char| {
        if c.is_ascii_alphanumeric() || "-_.".contains(c) {
            c
        } else {
            '_'
        }
    };
    format!(
        "{}-{}",
        SYSTEMS[entry.system].folder,
        game.chars().map(safe).collect::<String>()
    )
}

/// What a person's memory card of a system is kept by: it goes from game to game.
pub fn card_key(entry: &Entry, slot: u32) -> String {
    format!("{}-card{slot}", SYSTEMS[entry.system].folder)
}

/// What a file is known by: its path, so that a game is the same one after a restart.
fn file_id(path: &Path) -> String {
    let digest = Sha1::digest(path.as_os_str().as_encoded_bytes());
    digest.iter().take(10).map(|b| format!("{b:02x}")).collect()
}

enum Job {
    /// List these folders again, and say when they are listed.
    Scan(Vec<PathBuf>, Option<oneshot::Sender<Result<usize, String>>>),
    /// A game was identified.
    Found,
    /// A core came, which may know games that nothing else does.
    Cores,
    /// Re-check hub updates for all needed native cores now.
    CheckCores,
}

/// See the module.
pub struct Shelf {
    list: Arc<RwLock<Arc<List>>>,
    jobs: Sender<Job>,
}

impl Shelf {
    /// Opens the library in `file` and starts to list the folders. `changed` is called after each
    /// new list.
    ///
    /// `cores` gets the cores that the library needs to know its discs by their own ids, or every
    /// scanned system's native core when `all_native` is true (server-side streaming enabled).
    pub fn open(
        file: &Path,
        roots: Vec<PathBuf>,
        cores: Option<Arc<CoreUpdater>>,
        channels: Arc<RwLock<std::collections::BTreeMap<String, frontend::cores::Channel>>>,
        all_native: bool,
        changed: impl Fn(&List) + Send + 'static,
    ) -> Result<Self, String> {
        let library = Library::open(file, &[])?;
        let list = Arc::new(RwLock::new(Arc::new(List::default())));
        let (jobs, todo) = channel();
        let (to_list, wake) = (list.clone(), jobs.clone());
        std::thread::Builder::new()
            .name("shelf".into())
            .spawn(move || {
                run(
                    library,
                    &todo,
                    &wake,
                    &to_list,
                    cores.as_deref(),
                    &channels,
                    all_native,
                    &changed,
                )
            })
            .map_err(|e| e.to_string())?;
        let shelf = Self { list, jobs };
        let _ = shelf.jobs.send(Job::Scan(roots, None));
        Ok(shelf)
    }

    /// The games, as they were last listed.
    pub fn list(&self) -> Arc<List> {
        self.list
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Lists the folders again, and says how many games there are.
    pub async fn scan(&self, roots: Vec<PathBuf>) -> Result<usize, String> {
        let (done, told) = oneshot::channel();
        self.jobs
            .send(Job::Scan(roots, Some(done)))
            .map_err(|e| e.to_string())?;
        told.await.map_err(|e| e.to_string())?
    }

    /// Triggers an immediate native core update check for all needed systems.
    pub fn check_cores(&self) {
        let _ = self.jobs.send(Job::CheckCores);
    }
}

/// The folders of games under the admin's: each system's in it, or itself if it is a system's.
fn folders(roots: &[PathBuf]) -> Vec<(usize, PathBuf)> {
    let mut all = Vec::new();
    for root in roots {
        let own = root
            .file_name()
            .and_then(|name| places::match_system_folder(name.to_str()?))
            .and_then(frontend::system)
            .map(|system| (system, root.clone()));
        let inside = places::discover_in_root(root);
        // A folder "NES" with a folder "fds" in it is the NES's, with all that is in it.
        for found in own.map_or(inside, |own| vec![own]) {
            if !all.contains(&found) {
                all.push(found);
            }
        }
    }
    all
}

/// Whether games are known by their names only, which their contents have to confirm.
fn unconfirmed(library: &Library) -> bool {
    library
        .games
        .iter()
        .any(|game| game.id_kind == IdKind::Name && game.failed.is_none())
}

/// Lists the folders again. Games that their names tell are listed as such at once, and their
/// contents are read after it, as saves are kept by them.
fn rescan(library: &mut Library, roots: &[PathBuf]) -> Result<(), String> {
    library.rescan(&folders(roots))?;
    if unconfirmed(library) {
        library.deep_scan_all();
    }
    Ok(())
}

/// The emulators whose native cores should be downloaded: arcade/disc systems for library
/// identification, plus every scanned system when `all_native` is true (streaming enabled).
fn needed(library: &Library, all_native: bool) -> Vec<String> {
    let mut all: Vec<String> = library
        .games
        .iter()
        .filter(|game| {
            all_native
                || game.is_arcade()
                || identify::is_disc_of(SYSTEMS[game.system].folder, &game.path)
        })
        .filter_map(|game| SYSTEMS[game.system].emulator_id().map(str::to_owned))
        .collect();
    all.sort();
    all.dedup();
    all
}

fn channel_overrides(
    channels: &RwLock<std::collections::BTreeMap<String, frontend::cores::Channel>>,
) -> HashMap<String, frontend::cores::Channel> {
    channels
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|(k, &v)| (k.clone(), v))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn run(
    mut library: Library,
    jobs: &Receiver<Job>,
    wake: &Sender<Job>,
    list: &RwLock<Arc<List>>,
    cores: Option<&CoreUpdater>,
    channels: &RwLock<std::collections::BTreeMap<String, frontend::cores::Channel>>,
    all_native: bool,
    changed: &dyn Fn(&List),
) {
    let found = wake.clone();
    library.set_waker(Waker::from_fn(move || {
        let _ = found.send(Job::Found);
    }));
    if let Some(cores) = cores {
        let came = wake.clone();
        cores.set_waker(Waker::from_fn(move || {
            let _ = came.send(Job::Cores);
        }));
    }
    let mut roots = Vec::new();
    let mut listed = Instant::now();
    let mut waiting = false;
    loop {
        let job = if waiting {
            match jobs.recv_timeout(GATHER.saturating_sub(listed.elapsed())) {
                Ok(job) => Some(job),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match jobs.recv() {
                Ok(job) => Some(job),
                Err(_) => return,
            }
        };
        let mut done = None;
        match job {
            Some(Job::Scan(now, tell)) => {
                roots = now;
                let result = rescan(&mut library, &roots);
                if let Some(cores) = cores {
                    let needed = needed(&library, all_native);
                    if !needed.is_empty() {
                        cores.sync_async(needed, channel_overrides(channels));
                    }
                }
                done = tell.map(|tell| (tell, result.map(|()| library.games.len())));
            }
            Some(Job::Found) => {
                // The last one is listed at once.
                let more = library.take_found() && library.working.1 < library.working.0;
                waiting = waiting || more;
                if more && listed.elapsed() < GATHER {
                    continue;
                }
            }
            Some(Job::Cores) => {
                if library.waits_for_core() {
                    if let Err(e) = rescan(&mut library, &roots) {
                        log::error!(target: "library", "{e}");
                    }
                } else if !all_native {
                    continue;
                }
            }
            Some(Job::CheckCores) => {
                if let Some(cores) = cores {
                    let needed = needed(&library, all_native);
                    cores.sync_async(needed, channel_overrides(channels));
                }
                continue;
            }
            None => {}
        }
        waiting = false;
        let now = Arc::new(List::of(&library));
        *list.write().unwrap_or_else(PoisonError::into_inner) = now.clone();
        listed = Instant::now();
        changed(&now);
        if let Some((tell, result)) = done {
            let _ = tell.send(result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nes(folder: &Path, name: &str, what: u8) {
        std::fs::create_dir_all(folder).expect("a folder");
        let mut file = b"NES\x1a".to_vec();
        file.resize(16 + 64, what);
        std::fs::write(folder.join(name), file).expect("a game");
    }

    async fn known(shelf: &Shelf, count: usize) -> Arc<List> {
        for _ in 0..400 {
            let list = shelf.list();
            if list.games.len() == count && list.games.iter().all(|(_, e)| e.identity.is_some()) {
                return list;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the games were not identified");
    }

    fn no_channels() -> Arc<RwLock<std::collections::BTreeMap<String, frontend::cores::Channel>>> {
        Arc::new(RwLock::new(std::collections::BTreeMap::new()))
    }

    #[tokio::test]
    async fn saves_stay_with_a_game_whatever_its_file_is_called() {
        let home = tempfile::tempdir().expect("a folder");
        let root = home.path().join("library");
        nes(
            &root.join("Nintendo - Nintendo Entertainment System (Headered)"),
            "One.nes",
            1,
        );
        nes(&root.join("nes"), "Another name.nes", 1);
        nes(&root.join("nes"), "Two.nes", 2);
        let file = home.path().join("library.sqlite");
        let shelf = Shelf::open(
            &file,
            vec![root.clone()],
            None,
            no_channels(),
            false,
            |_| {},
        )
        .expect("a library");
        let list = known(&shelf, 3).await;
        let key = |name: &str| {
            let (id, entry) = list
                .games
                .iter()
                .find(|(_, e)| e.path.ends_with(name))
                .expect("a game");
            save_key(id, entry)
        };
        assert_eq!(key("One.nes"), key("Another name.nes"));
        assert_ne!(key("One.nes"), key("Two.nes"));
        // The same files have the same ids after a restart.
        let again =
            Shelf::open(&file, vec![root], None, no_channels(), false, |_| {}).expect("a library");
        let ids = |list: &Arc<List>| {
            list.games
                .iter()
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&known(&again, 3).await), ids(&list));
    }

    fn snes(folder: &Path, name: &str, what: u8) {
        std::fs::create_dir_all(folder).expect("a folder");
        std::fs::write(folder.join(name), vec![what; 32768]).expect("a game");
    }

    /// The save key of each file, by its name, once the contents of all are read.
    async fn keys(shelf: &Shelf, count: usize) -> HashMap<String, String> {
        for _ in 0..400 {
            let list = shelf.list();
            if list.games.len() == count
                && list.games.iter().all(|(_, e)| e.id_kind == IdKind::Hash)
            {
                let name = |e: &Entry| e.path.file_name().unwrap().to_string_lossy().into_owned();
                return list
                    .games
                    .iter()
                    .map(|(id, e)| (name(e), save_key(id, e)))
                    .collect();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the games' contents were not read");
    }

    #[tokio::test]
    async fn a_name_alone_never_decides_whose_saves_they_are() {
        let home = tempfile::tempdir().expect("a folder");
        let root = home.path().join("library");
        // Both names are the one title's, and the contents are two games.
        snes(&root.join("snes"), "Super Mario World (USA).sfc", 1);
        snes(&root.join("snes/changed"), "Super Mario World.sfc", 2);
        let file = home.path().join("library.sqlite");
        let shelf =
            Shelf::open(&file, vec![root], None, no_channels(), false, |_| {}).expect("a library");
        let keys = keys(&shelf, 2).await;
        assert_ne!(
            keys["Super Mario World (USA).sfc"],
            keys["Super Mario World.sfc"]
        );
    }

    #[tokio::test]
    async fn saves_stay_with_a_game_that_gets_a_known_name() {
        let home = tempfile::tempdir().expect("a folder");
        let root = home.path().join("library");
        snes(&root.join("snes"), "my dump.sfc", 1);
        let file = home.path().join("library.sqlite");
        let shelf = Shelf::open(
            &file,
            vec![root.clone()],
            None,
            no_channels(),
            false,
            |_| {},
        )
        .expect("a library");
        let before = keys(&shelf, 1).await["my dump.sfc"].clone();
        let known = "Super Mario World (USA).sfc";
        std::fs::rename(root.join("snes/my dump.sfc"), root.join("snes").join(known)).unwrap();
        shelf.scan(vec![root]).await.expect("a scan");
        assert_eq!(keys(&shelf, 1).await[known], before);
    }

    #[test]
    fn a_game_known_by_its_name_only_has_no_other_files_saves() {
        let home = tempfile::tempdir().expect("a folder");
        snes(&home.path().join("snes"), "Super Mario World (USA).sfc", 1);
        let folders = folders(&[home.path().into()]);
        let library = Library::open(&home.path().join("l.sqlite"), &folders).expect("a library");
        assert_eq!(library.games[0].id_kind, IdKind::Name);
        assert_eq!(save_key("abc", &library.games[0]), "snes-file-abc");
    }

    #[tokio::test]
    async fn a_system_folder_is_a_library_of_its_own() {
        let home = tempfile::tempdir().expect("a folder");
        let root = home.path().join("roms").join("nes");
        nes(&root.join("fds"), "Disk.nes", 3);
        nes(&root, "One.nes", 1);
        let file = home.path().join("library.sqlite");
        let shelf =
            Shelf::open(&file, Vec::new(), None, no_channels(), false, |_| {}).expect("a library");
        assert_eq!(shelf.scan(vec![root.clone()]).await, Ok(2));
        assert_eq!(shelf.scan(vec![root.clone(), root]).await, Ok(2));
        assert_eq!(shelf.scan(Vec::new()).await, Ok(0));
    }

    #[tokio::test]
    async fn only_the_servers_own_games_are_asked_about() {
        let home = tempfile::tempdir().expect("a folder");
        nes(&home.path().join("nes"), "One.nes", 1);
        let file = home.path().join("library.sqlite");
        let shelf = Shelf::open(
            &file,
            vec![home.path().into()],
            None,
            no_channels(),
            false,
            |_| {},
        )
        .expect("a library");
        let list = known(&shelf, 1).await;
        let id = list.games[0].1.identity.clone().expect("what it is").id;
        let ask = |system: &str, ids: &[&str]| {
            let ids = ids.iter().map(|id| (*id).to_owned()).collect();
            list.find(&GameRef {
                system: system.into(),
                ids,
            })
        };
        let found = ask("nes", &["unknown", &id]).expect("a game");
        assert_eq!(found.versions.len(), 1);
        // The server's own hashes go to the providers.
        assert!(found.versions[0].identity.file.is_some());
        assert!(ask("snes", &[&id]).is_none());
        assert!(ask("nowhere", &[&id]).is_none());
        assert!(ask("nes", &["unknown"]).is_none());
    }

    #[test]
    fn all_native_requests_cartridge_cores_for_streaming() {
        let home = tempfile::tempdir().expect("a folder");
        nes(&home.path().join("nes"), "One.nes", 1);
        let snes_dir = home.path().join("snes");
        std::fs::create_dir_all(&snes_dir).expect("snes dir");
        std::fs::write(snes_dir.join("Game.sfc"), vec![0u8; 1024]).expect("snes rom");
        let file = home.path().join("library.sqlite");
        let mut library = Library::open(&file, &[]).expect("library");
        library
            .rescan(&folders(&[home.path().into()]))
            .expect("rescan");
        assert!(needed(&library, false).is_empty());
        assert_eq!(
            needed(&library, true),
            vec!["nesemu".to_owned(), "snesemu".to_owned()]
        );
    }
}
