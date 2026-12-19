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
    Channel, DEFAULT_MANIFEST_URL, ManifestAsset, ManifestChannels, download_asset, fetch_manifest,
    sha256_hex,
};
use serde::{Deserialize, Serialize};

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
}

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
    jobs: Sender<BTreeSet<String>>,
}

impl WebCores {
    /// The cores that are kept in the data folder, and those in `own`. `changed` is called when
    /// there is another one. Without `online`, nothing is downloaded.
    pub fn open(data: &Path, own: &Path, online: bool, changed: impl Fn() + Send + 'static) -> Self {
        let kept = data.join("web-cores");
        let mut all = BTreeMap::new();
        for entry in std::fs::read_dir(&kept).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|end| end == "json")
                && let Ok(text) = std::fs::read(&path)
                && let Ok(core) = serde_json::from_slice::<WebCore>(&text)
                && file_of(&kept, &core).is_file()
            {
                all.insert(core.id.clone(), core);
            }
        }
        let known: Known = Arc::new(RwLock::new(all));
        let coming: Coming =
            Arc::new(RwLock::new(own_cores(own).into_iter().map(|(id, ..)| id).collect()));
        let (jobs, todo) = channel();
        let keeper = Keeper {
            own: own.to_owned(),
            kept: kept.clone(),
            known: known.clone(),
            coming: coming.clone(),
            url: std::env::var("EMUFORGE_MANIFEST_URL")
                .ok()
                .filter(|url| !url.is_empty())
                .unwrap_or_else(|| DEFAULT_MANIFEST_URL.into()),
            online,
        };
        let spawned = std::thread::Builder::new()
            .name("web-cores".into())
            .spawn(move || keeper.run(&todo, &changed));
        if let Err(e) = spawned {
            log::error!(target: "core", "no cores for browsers: {e}");
        }
        let _ = jobs.send(BTreeSet::new());
        Self { own: own.to_owned(), kept, known, coming, online, jobs }
    }

    /// Those that are ready. When the admin's own folder changed, it is looked at again.
    pub fn list(&self) -> Vec<WebCore> {
        let all: Vec<WebCore> = self.read().values().cloned().collect();
        let own = own_cores(&self.own);
        let is_new = |(id, from, _): &(String, String, PathBuf)| {
            !all.iter().any(|core| core.id == *id && core.from == *from)
        };
        if own.iter().any(is_new) {
            let _ = self.jobs.send(BTreeSet::new());
        }
        all
    }

    /// The emulators that have no core yet, and whose first one is on its way.
    pub fn coming(&self) -> Vec<String> {
        let coming = self.coming.read().unwrap_or_else(PoisonError::into_inner);
        coming.iter().filter(|id| !self.read().contains_key(*id)).cloned().collect()
    }

    /// The library has games that these emulators play.
    pub fn want(&self, ids: BTreeSet<String>) {
        if self.online {
            let mut coming = self.coming.write().unwrap_or_else(PoisonError::into_inner);
            coming.extend(ids.iter().cloned());
        }
        let _ = self.jobs.send(ids);
    }

    /// A core, and its packed file.
    pub fn get(&self, id: &str) -> Option<(WebCore, PathBuf)> {
        let core = self.read().get(id)?.clone();
        let file = file_of(&self.kept, &core);
        Some((core, file))
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<String, WebCore>> {
        self.known.read().unwrap_or_else(PoisonError::into_inner)
    }
}

fn file_of(kept: &Path, core: &WebCore) -> PathBuf {
    kept.join(format!("{}-{}.wasm.gz", core.id, core.version))
}

/// The admin's own cores: each emulator's id, what says that its file is the same, and the file.
fn own_cores(folder: &Path) -> Vec<(String, String, PathBuf)> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut all: Vec<_> = entries
        .filter_map(|entry| {
            let path = entry.path();
            let id = path.file_name()?.to_str()?.strip_suffix(".wasm")?.to_owned();
            let meta = std::fs::metadata(&path).ok().filter(|meta| meta.is_file())?;
            let at = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
            Some((id, format!("own:{}:{}", meta.len(), at.as_millis()), path))
        })
        .collect();
    all.sort();
    all
}

struct Keeper {
    own: PathBuf,
    kept: PathBuf,
    known: Known,
    coming: Coming,
    url: String,
    online: bool,
}

impl Keeper {
    fn run(&self, todo: &Receiver<BTreeSet<String>>, changed: &dyn Fn()) {
        let mut wanted = BTreeSet::new();
        let mut asked = BTreeSet::new();
        let mut wait = AGAIN;
        loop {
            let due = match todo.recv_timeout(wait) {
                Ok(ids) => {
                    wanted.extend(ids);
                    wanted.extend(todo.try_iter().flatten());
                    false
                }
                Err(RecvTimeoutError::Timeout) => true,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            self.take_own(changed);
            if self.online && (due || wanted != asked) {
                match self.update(&wanted, changed) {
                    Ok(()) => {
                        asked.clone_from(&wanted);
                        wait = AGAIN;
                    }
                    Err(why) => {
                        log::warn!(target: "core", "cores for browsers: {why}");
                        wait = SOON;
                    }
                }
            }
            // What was asked for meanwhile is in the next round.
            let own: BTreeSet<String> =
                own_cores(&self.own).into_iter().map(|(id, ..)| id).collect();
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

    fn take_own(&self, changed: &dyn Fn()) {
        for (id, from, path) in own_cores(&self.own) {
            if self.knows(&id, &from) {
                continue;
            }
            let kept = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|wasm| self.keep(&id, "", &from, &wasm));
            match kept {
                Ok(()) => changed(),
                Err(why) => log::warn!(target: "core", "{}: {why}", path.display()),
            }
        }
    }

    fn update(&self, wanted: &BTreeSet<String>, changed: &dyn Fn()) -> Result<(), String> {
        let own: BTreeSet<String> = own_cores(&self.own).into_iter().map(|(id, ..)| id).collect();
        let wanted: BTreeSet<&String> = wanted.difference(&own).collect();
        if wanted.is_empty() {
            return Ok(());
        }
        let manifest = fetch_manifest(&self.url)?;
        let mut done = Ok(());
        for emulator in manifest.emulators.iter().filter(|e| wanted.contains(&e.id)) {
            // Some cores are not for a browser.
            let Some((channel, tag, asset)) = wasm_of(&emulator.channels) else { continue };
            let from = format!("hub:{tag}:{}", asset.sha256.as_deref().unwrap_or(""));
            if self.knows(&emulator.id, &from) {
                continue;
            }
            let kept = download_asset(asset)
                .and_then(|zip| unzip(&zip))
                .and_then(|wasm| self.keep(&emulator.id, tag, &from, &wasm));
            match kept {
                Ok(()) => {
                    let channel = channel.as_str();
                    log::info!(target: "core", "{} for browsers: {channel} {tag}", emulator.id);
                    changed();
                }
                // The others may come all the same, and this one is tried again soon.
                Err(why) => {
                    let why = format!("{}: {why}", emulator.id);
                    log::info!(target: "core", "{why}");
                    done = Err(why);
                }
            }
        }
        done
    }

    fn keep(&self, id: &str, tag: &str, from: &str, wasm: &[u8]) -> Result<(), String> {
        if !wasm.starts_with(b"\0asm") {
            return Err("it is no WebAssembly".into());
        }
        let says = |e: std::io::Error| e.to_string();
        let wasm = without_names(wasm);
        // The largest ones are worth less of it: they are somebody's own build.
        let level = if wasm.len() > 64 << 20 { 6 } else { 9 };
        let mut packer = GzEncoder::new(Vec::new(), Compression::new(level));
        packer.write_all(&wasm).map_err(says)?;
        let packed = packer.finish().map_err(says)?;
        let core = WebCore {
            id: id.into(),
            version: sha256_hex(&wasm)[..16].into(),
            size: wasm.len() as u64,
            packed: packed.len() as u64,
            tag: tag.into(),
            from: from.into(),
        };
        std::fs::create_dir_all(&self.kept).map_err(says)?;
        put(&file_of(&self.kept, &core), &packed).map_err(says)?;
        let about = serde_json::to_vec_pretty(&core).map_err(|e| e.to_string())?;
        put(&self.kept.join(format!("{id}.json")), &about).map_err(says)?;
        let mut known = self.known.write().unwrap_or_else(PoisonError::into_inner);
        let before = known.insert(id.into(), core.clone());
        if let Some(before) = before.filter(|before| before.version != core.version) {
            let _ = std::fs::remove_file(file_of(&self.kept, &before));
        }
        Ok(())
    }
}

/// Writes a file whole, or not at all.
fn put(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let new = path.with_extension("new");
    std::fs::write(&new, bytes)?;
    std::fs::rename(new, path)
}

/// An emulator's newest core for browsers: the stable one, or else the last build.
fn wasm_of(channels: &ManifestChannels) -> Option<(Channel, &str, &ManifestAsset)> {
    let stable = channels.stable.iter().map(|release| (Channel::Stable, release));
    let nightly = channels.nightly.iter().map(|release| (Channel::Nightly, release));
    stable.chain(nightly).find_map(|(channel, release)| {
        let asset = release.assets.iter().find(|asset| asset.kind == "wasm")?;
        Some((channel, release.tag.as_str(), asset))
    })
}

fn unzip(zip: &[u8]) -> Result<Vec<u8>, String> {
    let zip = forge_zip::Archive::open(zip)?;
    let core = zip.entries().iter().position(|entry| entry.name().ends_with(".wasm"));
    zip.read_entry(core.ok_or("there is no core in it")?, LARGEST)
}

/// Unpacks a core for a client that cannot.
pub fn unpack(packed: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut wasm = Vec::new();
    GzDecoder::new(packed).take(LARGEST).read_to_end(&mut wasm)?;
    Ok(wasm)
}

/// The module without what only a debugger reads, which is most of a build that has it.
fn without_names(wasm: &[u8]) -> Vec<u8> {
    let mut out = wasm[..8.min(wasm.len())].to_vec();
    let mut at = out.len();
    while at < wasm.len() {
        let start = at;
        let custom = wasm[at] == 0;
        let Some((size, from)) = number(wasm, at + 1) else { return wasm.to_vec() };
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
        let with: [(u8, &[u8]); 4] =
            [(1, b"types"), (0, b"\x0b.debug_info12345"), (0, b"\x05other!"), (0, b"\x04namexyz")];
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
        let cores = WebCores::open(home.path(), &own, false, move || {
            let _ = tell.send(());
        });
        let wait = |done: &dyn Fn() -> bool| {
            while !done() {
                told.recv_timeout(Duration::from_secs(10)).expect("a change");
            }
        };
        // One that cannot be used is not waited for either.
        wait(&|| cores.coming().is_empty());
        let list = cores.list();
        assert_eq!(list.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["a"]);
        let (first, file) = cores.get("a").expect("it");
        let packed = std::fs::read(&file).expect("its file");
        assert_eq!(unpack(&packed).expect("unpacked"), module(&[(1, b"one")]));

        std::fs::write(own.join("a.wasm"), module(&[(1, b"another")])).expect("a core");
        cores.list();
        wait(&|| cores.get("a").is_some_and(|(core, _)| core.version != first.version));
        let (second, _) = cores.get("a").expect("it");
        assert_ne!(first.version, second.version);
        assert!(!file.exists(), "the one before is gone");
        // It is there at once the next time.
        let again = WebCores::open(home.path(), &own, false, || {});
        assert_eq!(again.get("a").map(|(core, _)| core.version), Some(second.version));
    }
}
