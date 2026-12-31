//! **The cores that play in a browser.** They are the published ones, from the hub, for the systems
//! that the library has games of: each is checked, packed once and kept in the data folder, and a
//! new release takes the place of the one before. A `.wasm` in the admin's own folder of cores is
//! used instead of the hub's, such as one that was built here.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use frontend::cores::{
    Channel, DEFAULT_MANIFEST_URL, ManifestAsset, ManifestChannels, ManifestRelease,
    download_asset, fetch_manifest, sha256_hex,
};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

/// How often the hub is asked whether there are new ones.
const AGAIN: Duration = Duration::from_secs(24 * 60 * 60);

/// How soon it is asked again when it could not be reached.
const SOON: Duration = Duration::from_secs(10 * 60);

/// The largest core, unpacked.
const LARGEST: u64 = 512 << 20;

/// A core that is ready.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WebCore {
    /// The emulator that it is of.
    pub id: String,
    /// What it is, which changes with what is in it.
    pub version: String,
    /// Its size as it runs, and as it is sent.
    pub size: u64,
    pub packed: u64,
    /// Its release, or nothing for one of the admin's own.
    pub tag: String,
    /// What it was made from.
    from: String,
    /// The channel that it is of (`stable`, `nightly`), or `own`.
    #[serde(default)]
    pub channel: String,
    /// The releases that the hub had when it was asked the last time.
    #[serde(default)]
    pub stable: Option<String>,
    #[serde(default)]
    pub nightly: Option<String>,
    /// What it says of itself (`emuforge_hello`): its buttons and settings.
    #[serde(default)]
    pub hello: serde_json::Value,
    /// Short content hash of the optional companion GPU renderer (`<id>-gpu.mjs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_script: Option<String>,
    /// Whether this browser core requires a hardware GPU to render frames.
    #[serde(default)]
    pub requires_gpu: bool,
}

/// Whether a browser WebAssembly core requires a hardware GPU (WebGPU or WebGL2) to render.
/// Cores with full CPU software fallbacks (`vexemu`, `ps1emu`, `dsemu`, and all 2D cores)
/// return `false` so they still run when the browser falls back to CPU drawing.
pub fn requires_gpu_in_browser(id: &str) -> bool {
    matches!(id, "n64emu" | "dcemu")
}

/// What is said for the channel of a core from the admin's folder.
pub const OWN: &str = "own";

/// Which channel each emulator's core is taken from, where one is chosen. Without, it is the
/// admin's own core if there is one, and else the stable release.
pub type Channels = BTreeMap<String, Channel>;

type Known = Arc<RwLock<BTreeMap<String, WebCore>>>;

/// The emulators whose core is being fetched or packed, or may be there when the hub answered.
type Coming = Arc<RwLock<BTreeSet<String>>>;

/// See the module.
pub struct WebCores {
    own: PathBuf,
    kept: PathBuf,
    known: Known,
    coming: Coming,
    online: bool,
    /// Which channel is wanted of each, which comes a little later.
    channels: Arc<RwLock<Channels>>,
    jobs: Sender<Job>,
}

/// Summary of a synchronous on-disk reconciliation of `own-cores/` and `web-cores/`.
#[derive(Clone, Debug, Default, Serialize)]
pub struct DiskRefreshSummary {
    pub browser_cores: usize,
    pub own_cores: usize,
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub removed: Vec<String>,
}

impl DiskRefreshSummary {
    pub fn changed(&self) -> bool {
        !self.added.is_empty() || !self.updated.is_empty() || !self.removed.is_empty()
    }
}

/// Summary of an explicit hub update check (`POST /api/cores/check`).
#[derive(Clone, Debug, Default, Serialize)]
pub struct CheckSummary {
    pub online: bool,
    pub browser_cores: usize,
    pub updated: Vec<String>,
    pub error: Option<String>,
}

enum Job {
    /// The library has games that these emulators play.
    Want(BTreeSet<String>),
    /// Another channel is wanted of one.
    Channel,
    /// Reconciles `own-cores/` and `web-cores/` against disk without asking the hub.
    Refresh(Option<oneshot::Sender<DiskRefreshSummary>>),
    /// Asks the hub now, optionally replying with a summary when done.
    Check(Option<oneshot::Sender<CheckSummary>>),
}

impl WebCores {
    /// The cores that are kept in the data folder, and those in `own`. `changed` is called when
    /// there is another one. Without `online`, nothing is downloaded.
    pub fn open(
        data: &Path,
        own: &Path,
        online: bool,
        channels: Channels,
        changed: impl Fn() + Send + 'static,
    ) -> Self {
        let url = std::env::var("EMUFORGE_MANIFEST_URL")
            .ok()
            .filter(|url| !url.is_empty());
        let url = url.unwrap_or_else(|| DEFAULT_MANIFEST_URL.into());
        Self::open_at(url, data, own, online, channels, changed)
    }

    fn open_at(
        url: String,
        data: &Path,
        own: &Path,
        online: bool,
        channels: Channels,
        changed: impl Fn() + Send + 'static,
    ) -> Self {
        let kept = data.join("web-cores");
        let mut all = BTreeMap::new();
        for entry in std::fs::read_dir(&kept).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|end| end == "json")
                && let Ok(text) = std::fs::read(&path)
                && let Ok(mut core) = serde_json::from_slice::<WebCore>(&text)
                && file_of(&kept, &core).is_file()
            {
                // One from before cores were asked.
                if core.hello.is_null()
                    && let Ok(packed) = std::fs::read(file_of(&kept, &core))
                    && let Ok(hello) = unpack(&packed)
                        .map_err(|e| e.to_string())
                        .and_then(|w| hello_of(&w))
                {
                    core.hello = hello;
                    note(&kept, &core);
                }
                if core.channel.is_empty() {
                    let own = core.from.starts_with("own:");
                    core.channel = if own { OWN } else { "stable" }.into();
                }
                core.requires_gpu = requires_gpu_in_browser(&core.id);
                if let Some(ref ver) = core.gpu_script
                    && !gpu_file_of(&kept, &core.id, ver).is_file()
                {
                    core.gpu_script = None;
                }
                all.insert(core.id.clone(), core);
            }
        }
        let known: Known = Arc::new(RwLock::new(all));
        let coming: Coming = Arc::new(RwLock::new(
            own_cores(own).into_iter().map(|(id, ..)| id).collect(),
        ));
        let (jobs, todo) = channel();
        let channels = Arc::new(RwLock::new(channels));
        let keeper = Keeper {
            own: own.to_owned(),
            kept: kept.clone(),
            known: known.clone(),
            coming: coming.clone(),
            channels: channels.clone(),
            url,
            online,
        };
        let spawned = std::thread::Builder::new()
            .name("web-cores".into())
            .spawn(move || keeper.run(&todo, &changed));
        if let Err(e) = spawned {
            log::error!(target: "core", "no cores for browsers: {e}");
        }
        let _ = jobs.send(Job::Want(BTreeSet::new()));
        Self {
            own: own.to_owned(),
            kept,
            known,
            coming,
            online,
            channels,
            jobs,
        }
    }

    /// Those that are ready. When the admin's own folder or cached files changed, it is looked at again.
    pub fn list(&self) -> Vec<WebCore> {
        let all: Vec<WebCore> = self.read().values().cloned().collect();
        let own = own_used(&self.own, &self.channels);
        let own_ids: BTreeSet<&str> = own.iter().map(|(id, ..)| id.as_str()).collect();
        let is_new = |(id, from, ..): &(String, String, PathBuf, Option<PathBuf>)| {
            !all.iter().any(|core| core.id == *id && core.from == *from)
        };
        let has_stale = all.iter().any(|core| {
            !file_of(&self.kept, core).is_file()
                || ((core.channel == OWN || core.from.starts_with("own:"))
                    && !own_ids.contains(core.id.as_str()))
        });
        if own.iter().any(is_new) || has_stale {
            let _ = self.jobs.send(Job::Refresh(None));
        }
        all
    }

    /// The emulators that have no core yet, and whose first one is on its way.
    pub fn coming(&self) -> Vec<String> {
        let coming = self.coming.read().unwrap_or_else(PoisonError::into_inner);
        coming
            .iter()
            .filter(|id| !self.read().contains_key(*id))
            .cloned()
            .collect()
    }

    /// The library has games that these emulators play.
    pub fn want(&self, ids: BTreeSet<String>) {
        if self.online {
            let mut coming = self.coming.write().unwrap_or_else(PoisonError::into_inner);
            coming.extend(
                ids.iter()
                    .filter(|id| frontend::cores::plays_in_browsers(id))
                    .cloned(),
            );
        }
        let _ = self.jobs.send(Job::Want(ids));
    }

    /// Takes an emulator's core from this channel from now on, or the admin's own one.
    #[cfg(test)]
    pub fn take_from(&self, id: &str, channel: Option<Channel>) {
        self.set_channel(id, channel, self.own().contains(id));
    }

    /// Updates the channel preference for `id`, taking into account whether *any* own build
    /// (browser `.wasm` or native `.so`) exists on disk so explicitly selecting `Stable` overrides
    /// an own native core too.
    pub fn set_channel(&self, id: &str, channel: Option<Channel>, has_any_own: bool) {
        let usual =
            channel.unwrap_or_default() == Channel::Stable && (channel.is_none() || !has_any_own);
        let mut channels = self
            .channels
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        match channel {
            Some(channel) if !usual => channels.insert(id.into(), channel),
            _ => channels.remove(id),
        };
        drop(channels);
        let _ = self.jobs.send(Job::Channel);
    }

    /// Shared handle to the server's per-emulator channel map (used by native streaming and
    /// `CoreUpdater` so browser and native cores always agree).
    pub fn channels_handle(&self) -> Arc<RwLock<Channels>> {
        Arc::clone(&self.channels)
    }

    /// The emulators that there is an own core of.
    pub fn own(&self) -> BTreeSet<String> {
        own_cores(&self.own)
            .into_iter()
            .map(|(id, ..)| id)
            .collect()
    }

    /// The channels that are chosen.
    pub fn channels(&self) -> Channels {
        self.channels
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Reconciles `own-cores/` and `web-cores/` against disk now and returns what changed.
    pub async fn refresh_from_disk(&self) -> DiskRefreshSummary {
        let (tx, rx) = oneshot::channel();
        if self.jobs.send(Job::Refresh(Some(tx))).is_err() {
            return DiskRefreshSummary::default();
        }
        rx.await.unwrap_or_default()
    }

    /// Asks the hub for newer ones now (fire-and-forget).
    #[cfg(test)]
    pub fn check(&self) {
        let _ = self.jobs.send(Job::Check(None));
    }

    /// Reconciles disk and asks the hub for newer browser cores now, returning a summary.
    pub async fn check_now(&self) -> CheckSummary {
        let (tx, rx) = oneshot::channel();
        if self.jobs.send(Job::Check(Some(tx))).is_err() {
            return CheckSummary {
                online: self.online,
                browser_cores: self.read().len(),
                updated: Vec::new(),
                error: Some("core worker stopped".into()),
            };
        }
        rx.await.unwrap_or_else(|_| CheckSummary {
            online: self.online,
            browser_cores: self.read().len(),
            updated: Vec::new(),
            error: Some("core update check cancelled".into()),
        })
    }

    /// Whether cores are downloaded.
    pub fn online(&self) -> bool {
        self.online
    }

    /// A core, and its packed file.
    pub fn get(&self, id: &str) -> Option<(WebCore, PathBuf)> {
        let core = self.read().get(id)?.clone();
        let file = file_of(&self.kept, &core);
        Some((core, file))
    }

    /// A core's optional sidecar GPU renderer script (`<id>-gpu.mjs`), version and packed file.
    pub fn get_gpu_script(&self, id: &str) -> Option<(String, PathBuf)> {
        let core = self.read().get(id)?.clone();
        let ver = core.gpu_script?;
        let file = gpu_file_of(&self.kept, &core.id, &ver);
        file.is_file().then_some((ver, file))
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<String, WebCore>> {
        self.known.read().unwrap_or_else(PoisonError::into_inner)
    }
}

fn file_of(kept: &Path, core: &WebCore) -> PathBuf {
    kept.join(format!("{}-{}.wasm.gz", core.id, core.version))
}

fn gpu_file_of(kept: &Path, id: &str, version: &str) -> PathBuf {
    kept.join(format!("{id}-{version}-gpu.mjs.gz"))
}

/// The admin's own cores: each emulator's id, what says that its files are the same, the `.wasm`
/// file, and an optional sidecar `<id>-gpu.mjs` file beside it.
fn own_cores(folder: &Path) -> Vec<(String, String, PathBuf, Option<PathBuf>)> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut all: Vec<_> = entries
        .filter_map(|entry| {
            let path = entry.path();
            let id = path
                .file_name()?
                .to_str()?
                .strip_suffix(".wasm")?
                .to_owned();
            let meta = std::fs::metadata(&path)
                .ok()
                .filter(|meta| meta.is_file())?;
            let at = meta
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?;
            let gpu_path = folder.join(format!("{id}-gpu.mjs"));
            let (gpu_stamp, gpu) = match std::fs::metadata(&gpu_path)
                .ok()
                .filter(|m| m.is_file())
                .and_then(|m| {
                    let gat = m
                        .modified()
                        .ok()?
                        .duration_since(std::time::UNIX_EPOCH)
                        .ok()?;
                    Some((m.len(), gat.as_millis()))
                }) {
                Some((glen, gat)) => (format!(":gpu:{glen}:{gat}"), Some(gpu_path)),
                None => (String::new(), None),
            };
            Some((
                id,
                format!("own:{}:{}{gpu_stamp}", meta.len(), at.as_millis()),
                path,
                gpu,
            ))
        })
        .collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

/// Those of them that are used: where no channel is chosen.
fn own_used(
    folder: &Path,
    channels: &RwLock<Channels>,
) -> Vec<(String, String, PathBuf, Option<PathBuf>)> {
    let channels = channels.read().unwrap_or_else(PoisonError::into_inner);
    own_cores(folder)
        .into_iter()
        .filter(|(id, ..)| !channels.contains_key(id))
        .collect()
}

struct Keeper {
    own: PathBuf,
    kept: PathBuf,
    known: Known,
    coming: Coming,
    url: String,
    online: bool,
    channels: Arc<RwLock<Channels>>,
}

impl Keeper {
    fn run(&self, todo: &Receiver<Job>, changed: &dyn Fn()) {
        let mut wanted = BTreeSet::new();
        let mut asked = BTreeSet::new();
        let mut wait = AGAIN;
        loop {
            let mut refresh_replies = Vec::new();
            let mut check_replies = Vec::new();
            let mut due = match todo.recv_timeout(wait) {
                Ok(job) => {
                    let mut other = false;
                    for job in std::iter::once(job).chain(todo.try_iter()) {
                        match job {
                            Job::Want(ids) => wanted.extend(ids),
                            Job::Channel => other = true,
                            Job::Refresh(reply) => {
                                if let Some(tx) = reply {
                                    refresh_replies.push(tx);
                                }
                            }
                            Job::Check(reply) => {
                                other = true;
                                if let Some(tx) = reply {
                                    check_replies.push(tx);
                                }
                            }
                        }
                    }
                    other
                }
                Err(RecvTimeoutError::Timeout) => true,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let disk = self.reconcile_disk(changed);
            if disk.removed.iter().any(|id| wanted.contains(id)) {
                due = true;
            }
            for tx in refresh_replies {
                let _ = tx.send(disk.clone());
            }
            if self.online && (due || wanted != asked || !check_replies.is_empty()) {
                let (updated, error) = match self.update(&wanted, changed) {
                    Ok(updated) => {
                        asked.clone_from(&wanted);
                        wait = AGAIN;
                        (updated, None)
                    }
                    Err((updated, why)) => {
                        log::warn!(target: "core", "cores for browsers: {why}");
                        wait = SOON;
                        (updated, Some(why))
                    }
                };
                if !check_replies.is_empty() {
                    let browser_cores = self
                        .known
                        .read()
                        .unwrap_or_else(PoisonError::into_inner)
                        .len();
                    let summary = CheckSummary {
                        online: true,
                        browser_cores,
                        updated,
                        error,
                    };
                    for tx in check_replies {
                        let _ = tx.send(summary.clone());
                    }
                }
            } else if !check_replies.is_empty() {
                let browser_cores = self
                    .known
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .len();
                let summary = CheckSummary {
                    online: self.online,
                    browser_cores,
                    updated: disk.updated.clone(),
                    error: None,
                };
                for tx in check_replies {
                    let _ = tx.send(summary.clone());
                }
            }
            // What was asked for meanwhile is in the next round.
            let own: BTreeSet<String> = own_cores(&self.own)
                .into_iter()
                .map(|(id, ..)| id)
                .collect();
            let some = {
                let mut coming = self.coming.write().unwrap_or_else(PoisonError::into_inner);
                let before = coming.len();
                coming.retain(|id| !wanted.contains(id) && !own.contains(id));
                before != coming.len()
            };
            if some {
                changed();
            }
        }
    }

    fn knows(&self, id: &str, from: &str) -> bool {
        let known = self.known.read().unwrap_or_else(PoisonError::into_inner);
        known.get(id).is_some_and(|core| core.from == from)
    }

    /// Reconciles `known` against both `self.own` (`own-cores/`) and `self.kept` (`web-cores/`):
    /// prunes deleted own cores and missing cached `.wasm.gz` files, reloads any valid files
    /// added directly under `web-cores/`, and packs newly added or modified own cores.
    fn reconcile_disk(&self, changed: &dyn Fn()) -> DiskRefreshSummary {
        let used = own_used(&self.own, &self.channels);
        let used_ids: BTreeSet<&str> = used.iter().map(|(id, ..)| id.as_str()).collect();
        let mut added = Vec::new();
        let mut updated = Vec::new();
        let mut removed = Vec::new();

        // 1. Prune entries whose cached `.wasm.gz` or source `own-cores/<id>.wasm` disappeared.
        let mut to_remove: Vec<(String, WebCore)> = Vec::new();
        let mut gpu_cleared = Vec::new();
        {
            let mut known = self.known.write().unwrap_or_else(PoisonError::into_inner);
            for (id, core) in known.iter_mut() {
                let cached_ok = file_of(&self.kept, core).is_file();
                let is_own = core.channel == OWN || core.from.starts_with("own:");
                if !cached_ok || (is_own && !used_ids.contains(id.as_str())) {
                    to_remove.push((id.clone(), core.clone()));
                } else if let Some(ref ver) = core.gpu_script
                    && !gpu_file_of(&self.kept, &core.id, ver).is_file()
                {
                    core.gpu_script = None;
                    note(&self.kept, core);
                    gpu_cleared.push(id.clone());
                }
            }
            for (id, _) in &to_remove {
                known.remove(id);
            }
        }
        for (id, core) in to_remove {
            let _ = std::fs::remove_file(self.kept.join(format!("{id}.json")));
            let _ = std::fs::remove_file(file_of(&self.kept, &core));
            if let Some(ref ver) = core.gpu_script {
                let _ = std::fs::remove_file(gpu_file_of(&self.kept, &core.id, ver));
            }
            removed.push(id);
        }
        updated.extend(gpu_cleared);

        // 2. Pick up any valid cached `web-cores/*.json` added on disk while running.
        for entry in std::fs::read_dir(&self.kept)
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            if path.extension().is_some_and(|end| end == "json")
                && let Ok(text) = std::fs::read(&path)
                && let Ok(mut core) = serde_json::from_slice::<WebCore>(&text)
                && file_of(&self.kept, &core).is_file()
            {
                let is_own = core.channel == OWN || core.from.starts_with("own:");
                if is_own && !used_ids.contains(core.id.as_str()) {
                    continue;
                }
                core.requires_gpu = requires_gpu_in_browser(&core.id);
                if let Some(ref ver) = core.gpu_script
                    && !gpu_file_of(&self.kept, &core.id, ver).is_file()
                {
                    core.gpu_script = None;
                }
                let mut known = self.known.write().unwrap_or_else(PoisonError::into_inner);
                if !known.contains_key(&core.id) {
                    added.push(core.id.clone());
                    known.insert(core.id.clone(), core);
                }
            }
        }

        // 3. Pack any new or modified own cores from `own-cores/`.
        for (id, from, path, gpu_path) in used {
            if self.knows(&id, &from) {
                continue;
            }
            let existed = self
                .known
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&id);
            let kept = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|wasm| {
                    let gpu_mjs = gpu_path
                        .as_deref()
                        .map(|p| std::fs::read(p).map_err(|e| e.to_string()))
                        .transpose()?;
                    let known = self.known.read().unwrap_or_else(PoisonError::into_inner);
                    let tags = known
                        .get(&id)
                        .map(|c| (c.stable.clone(), c.nightly.clone()));
                    drop(known);
                    let (stable, nightly) = tags.unwrap_or_default();
                    let tags = (stable.as_deref(), nightly.as_deref());
                    self.keep(&id, (OWN, ""), tags, &from, &wasm, gpu_mjs.as_deref())
                });
            match kept {
                Ok(()) => {
                    if existed {
                        updated.push(id);
                    } else {
                        added.push(id);
                    }
                }
                Err(why) => log::warn!(target: "core", "{}: {why}", path.display()),
            }
        }

        added.sort();
        added.dedup();
        updated.sort();
        updated.dedup();
        removed.sort();
        removed.dedup();

        let summary = DiskRefreshSummary {
            browser_cores: self
                .known
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .len(),
            own_cores: own_cores(&self.own).len(),
            added,
            updated,
            removed,
        };
        if summary.changed() {
            changed();
        }
        summary
    }

    fn update(
        &self,
        wanted: &BTreeSet<String>,
        changed: &dyn Fn(),
    ) -> Result<Vec<String>, (Vec<String>, String)> {
        let own = own_used(&self.own, &self.channels)
            .into_iter()
            .map(|(id, ..)| id);
        let own: BTreeSet<String> = own.collect();
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        let manifest = fetch_manifest(&self.url).map_err(|e| (Vec::new(), e))?;
        let mut updated = Vec::new();
        let mut last_err: Option<String> = None;
        for emulator in manifest.emulators.iter().filter(|e| wanted.contains(&e.id)) {
            // Some cores are not for a browser.
            let wanted = (self.channels.read().unwrap_or_else(PoisonError::into_inner))
                .get(&emulator.id)
                .copied()
                .unwrap_or_default();
            let tags = tags_of(&emulator.channels);
            if own.contains(&emulator.id) {
                if self.releases_are(&emulator.id, OWN, tags) {
                    changed();
                }
                continue;
            }
            let Some((channel, tag, asset)) = wasm_of(&emulator.channels, wanted) else {
                continue;
            };
            let from = format!("hub:{tag}:{}", asset.sha256.as_deref().unwrap_or(""));
            if self.knows(&emulator.id, &from) {
                if self.releases_are(&emulator.id, channel.as_str(), tags) {
                    changed();
                }
                continue;
            }
            let kept =
                download_asset(asset)
                    .and_then(|zip| unzip(&zip))
                    .and_then(|(wasm, gpu_mjs)| {
                        self.keep(
                            &emulator.id,
                            (channel.as_str(), tag),
                            tags,
                            &from,
                            &wasm,
                            gpu_mjs.as_deref(),
                        )
                    });
            match kept {
                Ok(()) => {
                    let channel = channel.as_str();
                    log::info!(target: "core", "{} for browsers: {channel} {tag}", emulator.id);
                    updated.push(emulator.id.clone());
                    changed();
                }
                // The others may come all the same, and this one is tried again soon.
                Err(why) => {
                    let why = format!("{}: {why}", emulator.id);
                    log::info!(target: "core", "{why}");
                    last_err = Some(why);
                }
            }
        }
        match last_err {
            Some(why) => Err((updated, why)),
            None => Ok(updated),
        }
    }

    /// Notes which releases there are now. `true` when that is something new.
    fn releases_are(&self, id: &str, channel: &str, (stable, nightly): Tags<'_>) -> bool {
        let mut known = self.known.write().unwrap_or_else(PoisonError::into_inner);
        let Some(core) = known.get_mut(id) else {
            return false;
        };
        let before = (
            core.channel.clone(),
            core.stable.clone(),
            core.nightly.clone(),
        );
        core.channel = channel.into();
        (core.stable, core.nightly) = (stable.map(Into::into), nightly.map(Into::into));
        let new = before
            != (
                core.channel.clone(),
                core.stable.clone(),
                core.nightly.clone(),
            );
        if new {
            note(&self.kept, core);
        }
        new
    }

    fn keep(
        &self,
        id: &str,
        (channel, tag): (&str, &str),
        (stable, nightly): Tags<'_>,
        from: &str,
        wasm: &[u8],
        gpu_mjs: Option<&[u8]>,
    ) -> Result<(), String> {
        if !wasm.starts_with(b"\0asm") {
            return Err("it is no WebAssembly".into());
        }
        let says = |e: std::io::Error| e.to_string();
        let wasm = without_names(wasm);
        let hello = hello_of(&wasm).unwrap_or_else(|why| {
            log::info!(target: "core", "{id} does not say what it is: {why}");
            serde_json::Value::Null
        });
        // The largest ones are worth less of it: they are somebody's own build.
        let level = if wasm.len() > 64 << 20 { 6 } else { 9 };
        let mut packer = GzEncoder::new(Vec::new(), Compression::new(level));
        packer.write_all(&wasm).map_err(says)?;
        let packed = packer.finish().map_err(says)?;
        std::fs::create_dir_all(&self.kept).map_err(says)?;
        let gpu_script = if let Some(script) = gpu_mjs.filter(|s| !s.is_empty()) {
            let gpu_ver = sha256_hex(script)[..16].to_owned();
            let mut gpacker = GzEncoder::new(Vec::new(), Compression::new(9));
            gpacker.write_all(script).map_err(says)?;
            let gpacked = gpacker.finish().map_err(says)?;
            put(&gpu_file_of(&self.kept, id, &gpu_ver), &gpacked).map_err(says)?;
            Some(gpu_ver)
        } else {
            None
        };
        let core = WebCore {
            id: id.into(),
            version: sha256_hex(&wasm)[..16].into(),
            size: wasm.len() as u64,
            packed: packed.len() as u64,
            tag: tag.into(),
            from: from.into(),
            channel: channel.into(),
            stable: stable.map(Into::into),
            nightly: nightly.map(Into::into),
            hello,
            gpu_script,
            requires_gpu: requires_gpu_in_browser(id),
        };
        put(&file_of(&self.kept, &core), &packed).map_err(says)?;
        let about = serde_json::to_vec_pretty(&core).map_err(|e| e.to_string())?;
        put(&self.kept.join(format!("{id}.json")), &about).map_err(says)?;
        let mut known = self.known.write().unwrap_or_else(PoisonError::into_inner);
        let before = known.insert(id.into(), core.clone());
        if let Some(before) = before {
            if before.version != core.version {
                let _ = std::fs::remove_file(file_of(&self.kept, &before));
            }
            if let Some(ref old_gpu) = before.gpu_script
                && before.gpu_script != core.gpu_script
            {
                let _ = std::fs::remove_file(gpu_file_of(&self.kept, &before.id, old_gpu));
            }
        }
        Ok(())
    }
}

/// The tags of the stable release and of the last build, as far as there are such.
type Tags<'a> = (Option<&'a str>, Option<&'a str>);

/// Notes what is known of a core beside it.
fn note(kept: &Path, core: &WebCore) {
    if let Ok(about) = serde_json::to_vec_pretty(core) {
        let _ = put(&kept.join(format!("{}.json", core.id)), &about);
    }
}

/// How much a core may do to say what it is. They need a few million steps.
const HELLO_FUEL: u64 = 100_000_000;

/// **What a core says of itself**, asked as a page asks it. It can reach nothing here: a core has no
/// imports, and what it does is counted.
fn hello_of(wasm: &[u8]) -> Result<serde_json::Value, String> {
    let ask = || {
        let mut config = wasmi::Config::default();
        config
            .compilation_mode(wasmi::CompilationMode::Lazy)
            .consume_fuel(true);
        let engine = wasmi::Engine::new(&config);
        let module = wasmi::Module::new(&engine, wasm)?;
        let mut store = wasmi::Store::new(&engine, ());
        store.set_fuel(HELLO_FUEL)?;
        let core = wasmi::Linker::new(&engine).instantiate_and_start(&mut store, &module)?;
        let mut number = |name: &str| {
            core.get_typed_func::<(), i32>(&store, name)?
                .call(&mut store, ())
                .map(|n| n as u32 as usize)
        };
        let (at, length) = (number("emuforge_hello_ptr")?, number("emuforge_hello_len")?);
        let memory = core.get_memory(&store, "memory");
        let all = memory.map(|memory| memory.data(&store)).unwrap_or_default();
        Ok::<_, wasmi::Error>(
            all.get(at..at.saturating_add(length))
                .unwrap_or_default()
                .to_vec(),
        )
    };
    let hello = ask().map_err(|e| e.to_string())?;
    serde_json::from_slice(&hello).map_err(|e| e.to_string())
}

/// Writes a file whole, or not at all.
fn put(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let new = path.with_extension("new");
    std::fs::write(&new, bytes)?;
    std::fs::rename(new, path)
}

/// An emulator's newest core for browsers: of this channel, or else of the other one.
fn wasm_of(
    channels: &ManifestChannels,
    wanted: Channel,
) -> Option<(Channel, &str, &ManifestAsset)> {
    let stable = channels
        .stable
        .iter()
        .map(|release| (Channel::Stable, release));
    let nightly = channels
        .nightly
        .iter()
        .map(|release| (Channel::Nightly, release));
    let mut both: Vec<_> = stable.chain(nightly).collect();
    both.sort_by_key(|(channel, _)| *channel != wanted);
    both.into_iter().find_map(|(channel, release)| {
        let asset = release.assets.iter().find(|asset| asset.kind == "wasm")?;
        Some((channel, release.tag.as_str(), asset))
    })
}

fn tags_of(channels: &ManifestChannels) -> Tags<'_> {
    (
        tag_of(channels.stable.as_ref()),
        tag_of(channels.nightly.as_ref()),
    )
}

/// A release's tag, if it has a core for browsers.
fn tag_of(release: Option<&ManifestRelease>) -> Option<&str> {
    release
        .filter(|r| r.assets.iter().any(|a| a.kind == "wasm"))
        .map(|r| r.tag.as_str())
}

fn unzip(zip: &[u8]) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let zip = forge_zip::Archive::open(zip)?;
    let core = zip
        .entries()
        .iter()
        .position(|entry| entry.name().ends_with(".wasm"));
    let wasm = zip.read_entry(core.ok_or("there is no core in it")?, LARGEST)?;
    let gpu = zip.entries().iter().position(|entry| {
        let base = entry.name().rsplit('/').next().unwrap_or(entry.name());
        base.ends_with("-gpu.mjs") && base != "emuforge-gpu.mjs"
    });
    let gpu_mjs = gpu.map(|idx| zip.read_entry(idx, 16 << 20)).transpose()?;
    Ok((wasm, gpu_mjs))
}

/// Unpacks a core for a client that cannot.
pub fn unpack(packed: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut wasm = Vec::new();
    GzDecoder::new(packed)
        .take(LARGEST)
        .read_to_end(&mut wasm)?;
    Ok(wasm)
}

/// The module without what only a debugger reads, which is most of a build that has it.
fn without_names(wasm: &[u8]) -> Vec<u8> {
    let mut out = wasm[..8.min(wasm.len())].to_vec();
    let mut at = out.len();
    while at < wasm.len() {
        let start = at;
        let custom = wasm[at] == 0;
        let Some((size, from)) = number(wasm, at + 1) else {
            return wasm.to_vec();
        };
        let Some(end) = from.checked_add(size).filter(|end| *end <= wasm.len()) else {
            return wasm.to_vec();
        };
        let name = number(wasm, from).and_then(|(length, from)| wasm.get(from..from + length));
        let debug = name.is_some_and(|name| name == b"name" || name.starts_with(b".debug"));
        if !(custom && debug) {
            out.extend_from_slice(&wasm[start..end]);
        }
        at = end;
    }
    out
}

/// A number as WebAssembly writes it (LEB128), and where it ends.
fn number(bytes: &[u8], mut at: usize) -> Option<(usize, usize)> {
    let (mut value, mut shift) = (0usize, 0);
    loop {
        let byte = *bytes.get(at)?;
        at += 1;
        value |= usize::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some((value, at));
        }
        shift += 7;
        if shift > 28 {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(sections: &[(u8, &[u8])]) -> Vec<u8> {
        let mut out = b"\0asm\x01\0\0\0".to_vec();
        for (id, body) in sections {
            out.extend([*id, body.len() as u8]);
            out.extend(*body);
        }
        out
    }

    #[test]
    fn what_a_debugger_reads_is_left_out_and_nothing_else() {
        let kept: [(u8, &[u8]); 2] = [(1, b"types"), (0, b"\x05other!")];
        let with: [(u8, &[u8]); 4] = [
            (1, b"types"),
            (0, b"\x0b.debug_info12345"),
            (0, b"\x05other!"),
            (0, b"\x04namexyz"),
        ];
        assert_eq!(without_names(&module(&with)), module(&kept));
        // What is not as it should be stays as it is.
        let broken = [module(&kept), vec![3, 200]].concat();
        assert_eq!(without_names(&broken), broken);
    }

    #[test]
    fn an_own_core_is_taken_packed_and_replaced() {
        let home = tempfile::tempdir().expect("a folder");
        let own = home.path().join("own");
        std::fs::create_dir(&own).expect("a folder");
        std::fs::write(own.join("a.wasm"), module(&[(1, b"one")])).expect("a core");
        std::fs::write(own.join("b.wasm"), b"nothing").expect("no core");
        let (tell, told) = channel();
        let cores = WebCores::open(home.path(), &own, false, Channels::new(), move || {
            let _ = tell.send(());
        });
        let wait = |done: &dyn Fn() -> bool| {
            while !done() {
                told.recv_timeout(Duration::from_secs(10))
                    .expect("a change");
            }
        };
        // One that cannot be used is not waited for either.
        wait(&|| cores.coming().is_empty());
        let list = cores.list();
        assert_eq!(
            list.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["a"]
        );
        let (first, file) = cores.get("a").expect("it");
        let packed = std::fs::read(&file).expect("its file");
        assert_eq!(unpack(&packed).expect("unpacked"), module(&[(1, b"one")]));

        std::fs::write(own.join("a.wasm"), module(&[(1, b"another")])).expect("a core");
        cores.list();
        wait(&|| {
            cores
                .get("a")
                .is_some_and(|(core, _)| core.version != first.version)
        });
        let (second, _) = cores.get("a").expect("it");
        assert_ne!(first.version, second.version);
        assert!(!file.exists(), "the one before is gone");
        // It is there at once the next time.
        let again = WebCores::open(home.path(), &own, false, Channels::new(), || {});
        assert_eq!(
            again.get("a").map(|(core, _)| core.version),
            Some(second.version)
        );
    }

    /// A core that says only its name and version.
    fn core(version: &str) -> Vec<u8> {
        let hello = format!(r#"{{"emulator":{{"name":"nesemu","version":"{version}"}}}}"#);
        let text = format!(
            r#"(module (memory (export "memory") 1) (data (i32.const 64) "{}")
                (func (export "emuforge_hello_ptr") (result i32) (i32.const 64))
                (func (export "emuforge_hello_len") (result i32) (i32.const {})))"#,
            hello.replace('"', "\\22"),
            hello.len(),
        );
        wat::parse_str(text).expect("a module")
    }

    #[test]
    fn a_core_says_what_it_is_and_one_that_does_not_end_is_stopped() {
        assert_eq!(
            hello_of(&core("1.2.3")).expect("a hello")["emulator"]["version"],
            "1.2.3"
        );
        let endless = wat::parse_str(
            r#"(module (memory (export "memory") 1)
                (func (export "emuforge_hello_ptr") (result i32) (loop $l (br $l)) (i32.const 0))
                (func (export "emuforge_hello_len") (result i32) (i32.const 0)))"#,
        );
        assert!(hello_of(&endless.expect("a module")).is_err());
        assert!(hello_of(b"nothing").is_err());
    }

    /// A hub with a stable core and a nightly one.
    fn hub() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let url = format!("http://{}", listener.local_addr().expect("a port"));
        let packed = |version: &str| {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            let how = zip::write::SimpleFileOptions::default();
            zip.start_file("nesemu.wasm", how).expect("a file");
            zip.write_all(&core(version)).expect("a core");
            zip.finish().expect("a zip").into_inner()
        };
        let files = [packed("0.1.0"), packed("0.2.0")];
        let release = |tag: &str, at: usize| {
            serde_json::json!({ "tag": tag, "assets": [{ "kind": "wasm", "platform": "wasm",
                "file": "x.zip", "url": format!("{url}/{at}"), "sha256": sha256_hex(&files[at]) }] })
        };
        let channels =
            serde_json::json!({ "stable": release("0.1.0", 0), "nightly": release("abc1234", 1) });
        let manifest = serde_json::json!({ "emulators": [{ "id": "nesemu", "name": "nesemu", "channels": channels }] });
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (mut stream, mut asked) = (stream, [0; 2048]);
                let length = stream.read(&mut asked).unwrap_or(0);
                let body = match asked[..length].get(5) {
                    Some(b'0') => files[0].clone(),
                    Some(b'1') => files[1].clone(),
                    _ => manifest.to_string().into_bytes(),
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&[head.as_bytes(), &body].concat());
            }
        });
        url
    }

    #[test]
    fn a_core_is_taken_from_the_channel_that_is_chosen() {
        let home = tempfile::tempdir().expect("a folder");
        let (tell, told) = channel();
        let tell = move || {
            let _ = tell.send(());
        };
        let open = |channels| {
            let tell = tell.clone();
            WebCores::open_at(
                hub(),
                home.path(),
                &home.path().join("own"),
                true,
                channels,
                tell,
            )
        };
        let cores = open(Channels::new());
        let is = |cores: &WebCores, channel: &str, tag: &str, version: &str| {
            cores.get("nesemu").is_some_and(|(core, _)| {
                (core.channel.as_str(), core.tag.as_str()) == (channel, tag)
                    && core.hello["emulator"]["version"] == version
            })
        };
        let wait = |done: &dyn Fn() -> bool| {
            while !done() {
                told.recv_timeout(Duration::from_secs(10))
                    .expect("a change");
            }
        };
        cores.want(BTreeSet::from(["nesemu".into()]));
        wait(&|| is(&cores, "stable", "0.1.0", "0.1.0"));
        cores.take_from("nesemu", Some(Channel::Nightly));
        wait(&|| is(&cores, "nightly", "abc1234", "0.2.0"));
        let (its, _) = cores.get("nesemu").expect("a core");
        assert_eq!(
            (its.stable.as_deref(), its.nightly.as_deref()),
            (Some("0.1.0"), Some("abc1234"))
        );
        cores.take_from("nesemu", Some(Channel::Stable));
        wait(&|| is(&cores, "stable", "0.1.0", "0.1.0"));

        // One of the admin's own is used until a channel is chosen, and again after that.
        let own = home.path().join("own");
        std::fs::create_dir_all(&own).expect("a folder");
        std::fs::write(own.join("nesemu.wasm"), core("9.9.9")).expect("a file");
        cores.check();
        wait(&|| is(&cores, "own", "", "9.9.9"));
        let (own, _) = cores.get("nesemu").expect("a core");
        assert_eq!(
            own.stable.as_deref(),
            Some("0.1.0"),
            "there is a release too"
        );
        cores.take_from("nesemu", Some(Channel::Stable));
        wait(&|| is(&cores, "stable", "0.1.0", "0.1.0"));
        cores.take_from("nesemu", None);
        wait(&|| is(&cores, "own", "", "9.9.9"));
    }

    #[test]
    fn gpu_renderer_script_is_extracted_from_zip_and_own_folder() {
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let how = zip::write::SimpleFileOptions::default();
        z.start_file("dcemu.wasm", how).expect("wasm");
        z.write_all(&core("0.1.0")).expect("write wasm");
        z.start_file("emuforge-gpu.mjs", how).expect("shared");
        z.write_all(b"// shared").expect("write shared");
        z.start_file("dcemu-gpu.mjs", how).expect("gpu");
        z.write_all(b"export const FORMAT = 'PVR2';")
            .expect("write gpu");
        let archive = z.finish().expect("zip").into_inner();

        let (wasm, gpu) = unzip(&archive).expect("unzip");
        assert!(wasm.starts_with(b"\0asm"));
        assert_eq!(gpu.as_deref(), Some(&b"export const FORMAT = 'PVR2';"[..]));

        let home = tempfile::tempdir().expect("tempdir");
        let own = home.path().join("own");
        std::fs::create_dir_all(&own).expect("own dir");
        std::fs::write(own.join("dcemu.wasm"), core("0.1.0")).expect("wasm");
        std::fs::write(own.join("dcemu-gpu.mjs"), b"export const FORMAT = 'PVR2';").expect("gpu");
        let (tell, told) = channel();
        let cores = WebCores::open_at(
            String::new(),
            home.path(),
            &own,
            false,
            Channels::new(),
            move || {
                let _ = tell.send(());
            },
        );
        while cores.get("dcemu").is_none() {
            told.recv_timeout(Duration::from_secs(5))
                .expect("own core loaded");
        }
        let (meta, _) = cores.get("dcemu").expect("dcemu meta");
        assert!(meta.requires_gpu);
        assert!(meta.gpu_script.is_some());
        let (ver, path) = cores.get_gpu_script("dcemu").expect("gpu script");
        assert_eq!(Some(ver), meta.gpu_script);
        let packed = std::fs::read(&path).expect("read packed gpu");
        assert_eq!(
            unpack(&packed).expect("unpack"),
            b"export const FORMAT = 'PVR2';"
        );
    }

    #[tokio::test]
    async fn deleted_own_core_and_cached_file_are_pruned_on_refresh() {
        let home = tempfile::tempdir().expect("tempdir");
        let own = home.path().join("own");
        std::fs::create_dir_all(&own).expect("own dir");
        std::fs::write(own.join("a.wasm"), module(&[(1, b"one")])).expect("write a");
        std::fs::write(own.join("b.wasm"), module(&[(1, b"two")])).expect("write b");

        let cores = WebCores::open_at(
            String::new(),
            home.path(),
            &own,
            false,
            Channels::new(),
            || {},
        );
        let first = cores.refresh_from_disk().await;
        assert_eq!(first.browser_cores, 2);
        assert_eq!(first.own_cores, 2);

        // Delete `a.wasm` from own-cores and delete `b`'s packed file from web-cores.
        std::fs::remove_file(own.join("a.wasm")).expect("remove a");
        let (_, b_file) = cores.get("b").expect("b exists");
        std::fs::remove_file(&b_file).expect("remove packed b");

        let after = cores.refresh_from_disk().await;
        assert!(
            after.removed.contains(&"a".to_owned()),
            "removed a: {after:?}"
        );
        assert!(cores.get("a").is_none(), "deleted own core must be gone");
        // `b` is still in own-cores, so its missing packed cache is rebuilt cleanly from own-cores.
        assert!(cores.get("b").is_some(), "own core b should be re-packed");
        assert_eq!(after.browser_cores, 1);
    }
}
