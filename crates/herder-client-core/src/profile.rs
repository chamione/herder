//! The client profile: every paired machine, in `<config_dir>/machines.json`.
//!
//! The file holds each machine's device key, so it is private to the user (mode 0600 in a 0700
//! directory) and replaced atomically on every change.
//!
//! Several clients may share a config dir at once, as the Mac app and the TUI do. Each change
//! is a read-modify-write of the file under an exclusive lock on `machines.lock` ([`update`]),
//! so no client overwrites another's change with its own stale copy, and every client re-reads
//! the file when it changes ([`stamp`]).

#[cfg(not(target_arch = "wasm32"))]
use std::fs::{self, DirBuilder, File, OpenOptions};
#[cfg(not(target_arch = "wasm32"))]
use std::io::{self, Write};
#[cfg(not(target_arch = "wasm32"))]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};

use herder_protocol::HostId;
use serde::{Deserialize, Serialize};

use crate::Error;

const FILE: &str = "machines.json";
const LOCK: &str = "machines.lock";

/// A paired machine as saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedMachine {
    /// The daemon's host id, from its hello.
    pub(crate) host_id: HostId,
    /// The daemon's host name, from its hello.
    pub(crate) name: String,
    /// Addresses from the link signed in with, as `host:port`, tried in order.
    pub(crate) addresses: Vec<String>,
    /// SHA-256 of the daemon's certificate, lowercase hex.
    pub(crate) fingerprint: String,
    /// The addresses the daemon named in the latest hello that named any, as saved
    /// ([`crate::address::advertised`]): what `addresses` follows ([`crate::address::follow`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) advertised: Vec<String>,
    /// The headers each tunnel address sends on its upgrade, for a proxy in front of it;
    /// secret, and kept on this device only.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) headers: crate::tunnel::Headers,
    /// Which of `addresses` the user pinned or disabled.
    #[serde(default, skip_serializing_if = "Routes::is_empty")]
    pub(crate) routes: Routes,
    /// This device's enrollment with the machine's WireGuard endpoint, a hub's
    /// (on its own, on each connection to the hub); secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) wireguard: Option<HubEnrollment>,
    /// This device's key for the machine, as PEM; secret.
    pub(crate) device_key: String,
    /// The machine's token for its Cloudflare relay, for a hub that has one: what this
    /// device's `relay+wss://` routes through it send; secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) relay_grant: Option<herder_protocol::RelayGrant>,
}

/// This device's enrollment with a hub's WireGuard endpoint, as saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HubEnrollment {
    /// This device's private key for it, base64; secret, never sent anywhere.
    pub(crate) private_key: String,
    /// The hub's public key, base64.
    pub(crate) hub_public_key: String,
    /// Where the device sends to, `host:port`.
    pub(crate) endpoint: String,
    /// The device's address inside the tunnel.
    pub(crate) address: String,
    /// The hub's herder port inside the tunnel, `ip:port`.
    pub(crate) hub_address: String,
}

/// Which of a machine's addresses the user pinned or disabled
/// ([`crate::Client::set_route`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Routes {
    /// The one address dialled, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pinned: Option<String>,
    /// Addresses never dialled; kept among the addresses so that a daemon's hello does not
    /// add them back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) disabled: Vec<String>,
}

impl Routes {
    fn is_empty(&self) -> bool {
        self.pinned.is_none() && self.disabled.is_empty()
    }

    /// Of `addresses`, in their order, the ones to dial: the pinned one alone when it is
    /// among them, else every one not disabled.
    pub(crate) fn dialled(&self, addresses: &[String]) -> Vec<String> {
        match &self.pinned {
            Some(pinned) if addresses.contains(pinned) => vec![pinned.clone()],
            _ => addresses
                .iter()
                .filter(|address| !self.disabled.contains(address))
                .cloned()
                .collect(),
        }
    }

    /// Forgets the choices about addresses not among `addresses`.
    pub(crate) fn keep(&mut self, addresses: &[String]) {
        if self.pinned.as_ref().is_some_and(|p| !addresses.contains(p)) {
            self.pinned = None;
        }
        self.disabled.retain(|address| addresses.contains(address));
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Profile {
    machines: Vec<SavedMachine>,
    /// The machines forgotten on this device, which a hub's list of its hosts never adds back
    /// (`crate::discover`); a machine signed in to again leaves it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    forgotten: Vec<HostId>,
}

/// The machines saved in `dir`; none when the file does not exist yet.
pub(crate) fn load(dir: &Path) -> Result<Vec<SavedMachine>, Error> {
    read(dir).map(|profile| profile.machines)
}

/// The machines forgotten on this device; none when the profile cannot be read.
pub(crate) fn forgotten(dir: &Path) -> Vec<HostId> {
    read(dir)
        .map(|profile| profile.forgotten)
        .unwrap_or_default()
}

/// Notes that `host_id` was forgotten on this device, under the profile's lock.
pub(crate) fn forget(dir: &Path, host_id: &HostId) -> Result<(), Error> {
    let lock = lock(dir, LOCK).map_err(|message| Error::Local {
        message: format!("locking the profile: {message}"),
    })?;
    let mut profile = read(dir)?;
    if !profile.forgotten.contains(host_id) {
        profile.forgotten.push(host_id.clone());
    }
    write(dir, &profile)?;
    drop(lock);
    Ok(())
}

/// Takes `host_id` off the machines forgotten on this device, under the profile's lock.
pub(crate) fn unforget(dir: &Path, host_id: &HostId) -> Result<(), Error> {
    let lock = lock(dir, LOCK).map_err(|message| Error::Local {
        message: format!("locking the profile: {message}"),
    })?;
    let mut profile = read(dir)?;
    if profile.forgotten.contains(host_id) {
        profile.forgotten.retain(|forgotten| forgotten != host_id);
        write(dir, &profile)?;
    }
    drop(lock);
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
/// The profile saved in `dir`; empty when the file does not exist yet.
fn read(dir: &Path) -> Result<Profile, Error> {
    let path = dir.join(FILE);
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<Profile>(&bytes).map_err(|err| Error::Local {
            message: format!("{} is not a valid profile: {err}", path.display()),
        }),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Profile::default()),
        Err(err) => Err(Error::Local {
            message: format!("reading {}: {err}", path.display()),
        }),
    }
}

/// Applies `change` to the machines saved in `dir`, as the file holds them now, and saves the
/// result, all under an exclusive lock that every client sharing `dir` takes: the machines as
/// saved, and what `change` returned. Nothing is saved when `change` fails.
pub(crate) fn update<T>(
    dir: &Path,
    change: impl FnOnce(&mut Vec<SavedMachine>) -> Result<T, Error>,
) -> Result<(Vec<SavedMachine>, T), Error> {
    let lock = lock(dir, LOCK).map_err(|message| Error::Local {
        message: format!("locking the profile: {message}"),
    })?;
    let mut profile = read(dir)?;
    let changed = change(&mut profile.machines)?;
    let machines = &profile.machines;
    profile
        .forgotten
        .retain(|host_id| !machines.iter().any(|m| &m.host_id == host_id));
    write(dir, &profile)?;
    drop(lock);
    Ok((profile.machines, changed))
}

#[cfg(not(target_arch = "wasm32"))]
/// Takes the exclusive lock `name` in `dir`, creating `dir` if missing; held until the file is
/// dropped.
pub(crate) fn lock(dir: &Path, name: &str) -> Result<File, String> {
    create_private_dir(dir)?;
    let path = dir.join(name);
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(|err| format!("opening {}: {err}", path.display()))?;
    file.lock()
        .map_err(|err| format!("locking {}: {err}", path.display()))?;
    Ok(file)
}

#[cfg(not(target_arch = "wasm32"))]
/// What identifies the profile file's current version: it is replaced, never written in
/// place, so a change gives it a new inode. `None` while there is no file.
pub(crate) fn stamp(dir: &Path) -> Option<(u64, u64, i64, i64, u64)> {
    let meta = fs::metadata(dir.join(FILE)).ok()?;
    Some((
        meta.dev(),
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.size(),
    ))
}

/// Replaces the saved machines in `dir` with `machines`.
#[cfg(test)]
pub(crate) fn save(dir: &Path, machines: &[SavedMachine]) -> Result<(), Error> {
    write(
        dir,
        &Profile {
            machines: machines.to_vec(),
            forgotten: Vec::new(),
        },
    )
}

#[cfg(not(target_arch = "wasm32"))]
/// Replaces the profile in `dir` with `profile`.
fn write(dir: &Path, profile: &Profile) -> Result<(), Error> {
    let json = serde_json::to_vec_pretty(profile).map_err(|err| Error::Local {
        message: format!("encoding the profile: {err}"),
    })?;
    write_private(dir, FILE, &json).map_err(|message| Error::Local {
        message: format!("saving the profile: {message}"),
    })
}

#[cfg(not(target_arch = "wasm32"))]
/// Replaces `dir/file` with `bytes` atomically, private to the user: mode 0600, in `dir`
/// created with mode 0700 if missing.
/// Each write's temporary file is its own, so clients sharing a config dir can replace the
/// same file at once.
pub(crate) fn write_private(dir: &Path, file: &str, bytes: &[u8]) -> Result<(), String> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    create_private_dir(dir)?;
    let tmp = dir.join(format!(
        "{file}.{}.{}.tmp",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    let write = || -> io::Result<()> {
        let mut out = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        fs::rename(&tmp, dir.join(file))?;
        File::open(dir)?.sync_all()
    };
    write().map_err(|err| {
        let _ = fs::remove_file(&tmp);
        format!("writing {}: {err}", dir.join(file).display())
    })
}

#[cfg(not(target_arch = "wasm32"))]
/// Creates `dir` with mode 0700 if missing.
fn create_private_dir(dir: &Path) -> Result<(), String> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|err| format!("creating {}: {err}", dir.display()))
}

/// The profile in a browser: one document in IndexedDB, in the database named after the
/// config dir, mirrored in memory so the profile reads and changes at once, as from a file.
///
/// [`refresh`] loads the document into the mirror, at first and then every
/// second as [`crate::Client`] follows the profile: what another tab of the web app saved
/// arrives so. Each change saves the whole document; tabs that change it within the same
/// moment keep the last one. Until the first load, nothing may change the profile, so that
/// nothing saved is overwritten unseen.
#[cfg(target_arch = "wasm32")]
mod web {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    use super::{FILE, Profile};
    use crate::Error;

    /// One config dir's profile, as this page last loaded or changed it.
    #[derive(Default)]
    struct Mirror {
        json: Option<String>,
        /// Goes up with every change of `json`, as a file's stamp changes.
        version: u64,
        /// Changes made here, so a load that raced one is not taken over it.
        changes: u64,
        /// Saves under way.
        saving: u32,
        loaded: bool,
    }

    thread_local! {
        static MIRRORS: RefCell<HashMap<PathBuf, Mirror>> = RefCell::default();
    }

    fn with<T>(dir: &Path, f: impl FnOnce(&mut Mirror) -> T) -> T {
        MIRRORS.with(|mirrors| f(mirrors.borrow_mut().entry(dir.to_owned()).or_default()))
    }

    /// The database a config dir's profile is kept in.
    fn database(dir: &Path) -> String {
        dir.display().to_string()
    }

    pub(super) fn read(dir: &Path) -> Result<Profile, Error> {
        match with(dir, |mirror| mirror.json.clone()) {
            None => Ok(Profile::default()),
            Some(json) => serde_json::from_str(&json).map_err(|err| Error::Local {
                message: format!("the profile in this browser is not valid: {err}"),
            }),
        }
    }

    pub(super) fn write(dir: &Path, profile: &Profile) -> Result<(), Error> {
        let json = serde_json::to_string(profile).map_err(|err| Error::Local {
            message: format!("encoding the profile: {err}"),
        })?;
        with(dir, |mirror| {
            mirror.json = Some(json.clone());
            mirror.version += 1;
            mirror.changes += 1;
            mirror.saving += 1;
        });
        let dir = dir.to_owned();
        crate::rt::spawn(async move {
            if let Err(err) = crate::web::save(&database(&dir), FILE, &json).await {
                tracing::warn!("saving the profile in this browser: {err}");
            }
            with(&dir, |mirror| mirror.saving -= 1);
        });
        Ok(())
    }

    /// What [`lock`] holds: nothing, as the page has one thread, and tabs keep the last
    /// change.
    pub(crate) struct Locked;

    /// Unlocking is nothing either; dropping the guard ends the change, as natively.
    impl Drop for Locked {
        fn drop(&mut self) {}
    }

    /// Locks nothing ([`Locked`]); fails until the profile was loaded.
    pub(crate) fn lock(dir: &Path, _: &str) -> Result<Locked, String> {
        if with(dir, |mirror| mirror.loaded) {
            Ok(Locked)
        } else {
            Err("the profile is still loading from this browser's storage".to_owned())
        }
    }

    pub(crate) fn stamp(dir: &Path) -> Option<u64> {
        with(dir, |mirror| {
            mirror.json.is_some().then_some(mirror.version)
        })
    }

    /// Loads the profile saved in this browser into the mirror, unless it changed here
    /// meanwhile, as that change is being saved.
    pub(crate) async fn refresh(dir: &Path) -> Result<(), String> {
        let changes = with(dir, |mirror| mirror.changes);
        let loaded = crate::web::load(&database(dir), FILE).await?;
        with(dir, |mirror| {
            if mirror.changes != changes || mirror.saving > 0 {
                return;
            }
            mirror.loaded = true;
            if mirror.json != loaded {
                mirror.json = loaded;
                mirror.version += 1;
            }
        });
        Ok(())
    }

    /// Waits until the profile was loaded once, so it may change; fails when this browser
    /// keeps no IndexedDB for the page, as a private window may not.
    pub(crate) async fn ready(dir: &Path) -> Result<(), Error> {
        let mut tries = 0;
        while !with(dir, |mirror| mirror.loaded) {
            if let Err(err) = refresh(dir).await {
                tries += 1;
                if tries == 3 {
                    return Err(Error::Local {
                        message: format!("loading the profile from this browser: {err}"),
                    });
                }
            }
            crate::rt::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        Ok(())
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use web::{lock, ready, refresh, stamp};
#[cfg(target_arch = "wasm32")]
use web::{read, write};

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn machine(host_id: &str) -> SavedMachine {
        SavedMachine {
            host_id: HostId::new(host_id),
            name: "box".into(),
            addresses: vec!["127.0.0.1:7447".into()],
            fingerprint: "ab".repeat(32),
            advertised: Vec::new(),
            headers: Default::default(),
            routes: Default::default(),
            wireguard: None,
            device_key: "secret".into(),
            relay_grant: None,
        }
    }

    #[test]
    fn machines_survive_a_save_and_the_file_is_private() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("herder");
        assert_eq!(load(&dir).unwrap(), Vec::new());
        assert_eq!(stamp(&dir), None);
        let machine = machine("host-1");
        save(&dir, std::slice::from_ref(&machine)).unwrap();
        let first = stamp(&dir);
        assert!(first.is_some());
        save(&dir, std::slice::from_ref(&machine)).unwrap();
        assert_ne!(stamp(&dir), first);
        assert_eq!(load(&dir).unwrap(), [machine]);
        let mode = fs::metadata(dir.join(FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        fs::write(dir.join(FILE), "not json").unwrap();
        assert!(matches!(load(&dir), Err(Error::Local { .. })));
    }

    #[test]
    fn a_pinned_address_is_dialled_alone_and_disabled_ones_never() {
        let addresses = ["a:1", "b:1", "c:1"].map(String::from);
        let mut routes = Routes::default();
        assert_eq!(routes.dialled(&addresses), addresses);
        routes.disabled.push("a:1".into());
        assert_eq!(routes.dialled(&addresses), ["b:1", "c:1"]);
        routes.pinned = Some("c:1".into());
        assert_eq!(routes.dialled(&addresses), ["c:1"]);
        // A pin on an address that is gone pins nothing.
        routes.keep(&addresses[..2]);
        assert_eq!(routes.pinned, None);
        assert_eq!(routes.dialled(&addresses[..2]), ["b:1"]);
        routes.keep(&addresses[1..]);
        assert!(routes.is_empty());
    }

    /// Updates from many writers at once, as from clients sharing the dir, all land.
    #[test]
    fn concurrent_updates_lose_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("herder");
        std::thread::scope(|scope| {
            for writer in 0..4 {
                let dir = &dir;
                scope.spawn(move || {
                    for n in 0..25 {
                        update(dir, |machines| {
                            machines.push(machine(&format!("host-{writer}-{n}")));
                            Ok(())
                        })
                        .unwrap();
                    }
                });
            }
        });
        assert_eq!(load(&dir).unwrap().len(), 100);
        // A failed change saves nothing.
        let failed = update(&dir, |machines| {
            machines.clear();
            Err::<(), _>(Error::Closed)
        });
        assert_eq!(failed, Err(Error::Closed));
        assert_eq!(load(&dir).unwrap().len(), 100);
    }

    /// Writers replacing the same file at once each use their own temporary file.
    #[test]
    fn concurrent_writes_of_one_file_all_succeed() {
        let tmp = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..50 {
                        write_private(tmp.path(), "file.json", b"{}").unwrap();
                    }
                });
            }
        });
        let files: Vec<_> = fs::read_dir(tmp.path()).unwrap().collect();
        assert_eq!(files.len(), 1);
    }
}
