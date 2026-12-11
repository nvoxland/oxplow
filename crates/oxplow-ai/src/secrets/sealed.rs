//! The secrets of one oxplow home, encrypted in `<home>/secrets.sqlite`
//! (`.context/settings.md` "Where secrets are kept").
//!
//! Each is sealed with XChaCha20-Poly1305 under the home's one key, with a
//! new random nonce for each save. What is sealed is bound to the secret's
//! name and the key's id, so a value copied to another row, or changed, is
//! refused. Names are readable: whether a secret is set is answered without
//! the key.
//!
//! Every process of a home reads the same file, so one sees at once what
//! another saved. Only the key is remembered.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use chacha20poly1305::aead::rand_core::RngCore;
use chacha20poly1305::aead::{Aead, KeyInit, OsRng, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};

use super::key::{KeySource, MachineKeys, SecretKey};
use super::{SecretError, SecretStore};

/// The file's name in the home.
pub const FILE: &str = "secrets.sqlite";

/// What `user_version` says of a file this oxplow reads.
const FORMAT: i64 = 1;

/// Sealed values are padded to a multiple of this, so one's length shows
/// only roughly.
const BLOCK: usize = 64;

const NONCE_BYTES: usize = 24;

/// A home's secrets. Made by [`SealedSecrets::for_home`].
pub struct SealedSecrets {
    path: PathBuf,
    source: Box<dyn KeySource>,
    /// Opened by the first use that finds, or makes, the file, with which
    /// file that was. Never held while the keychain is asked: it may wait for
    /// the person, and whether a secret is set is answered from here.
    conn: Mutex<Option<(FileId, Connection)>>,
    /// The keys used so far, by id: the keychain is asked once for one.
    keys: Mutex<HashMap<String, XChaCha20Poly1305>>,
}

impl SealedSecrets {
    /// The secrets of `home`: one store for the whole process, so its key is
    /// asked for once.
    pub fn for_home(home: &Path) -> Arc<Self> {
        static HOMES: LazyLock<Mutex<HashMap<PathBuf, Arc<SealedSecrets>>>> =
            LazyLock::new(Default::default);
        lock(&HOMES)
            .entry(home.to_path_buf())
            .or_insert_with(|| Arc::new(Self::new(home, Box::new(MachineKeys))))
            .clone()
    }

    pub(super) fn new(home: &Path, source: Box<dyn KeySource>) -> Self {
        Self {
            path: home.join(FILE),
            source,
            conn: Mutex::new(None),
            keys: Mutex::new(HashMap::new()),
        }
    }

    /// Run `work` on the open file; `None` when there is no file and `make`
    /// doesn't ask for one (nothing was ever saved here).
    fn with<T>(
        &self,
        make: bool,
        work: impl FnOnce(&mut Connection) -> Result<T, SecretError>,
    ) -> Result<Option<T>, SecretError> {
        let mut conn = lock(&self.conn);
        // A file removed, or replaced, under an open connection is gone, its
        // secrets too.
        let there = file_id(&self.path);
        if conn.as_ref().map(|(id, _)| id) != there.as_ref() {
            *conn = None;
        }
        if conn.is_none() {
            if there.is_none() && !make {
                return Ok(None);
            }
            let opened = open(&self.path)?;
            let id = file_id(&self.path)
                .ok_or_else(|| SecretError::Storage("the file was removed".into()))?;
            *conn = Some((id, opened));
        }
        let (_, conn) = conn.as_mut().expect("opened above");
        work(conn).map(Some)
    }

    /// The cipher of the key `id`, asked of the source once.
    fn cipher(&self, id: &str) -> Result<XChaCha20Poly1305, SecretError> {
        // Held while the source is asked: it may ask the person, and a
        // second reader then finds the answer.
        let mut keys = lock(&self.keys);
        if let Some(cipher) = keys.get(id) {
            return Ok(cipher.clone());
        }
        let key = match self.source.provided()? {
            Some(key) if key.id() == id => key,
            Some(_) => return Err(SecretError::OtherKey),
            None => self.source.kept(id)?.ok_or(SecretError::OtherKey)?,
        };
        let cipher = XChaCha20Poly1305::new(key.bytes().into());
        keys.insert(id.to_owned(), cipher.clone());
        Ok(cipher)
    }

    /// The id of the key to seal with: the home's, or a first one. A home
    /// whose secrets are under another key never gets a new one, which would
    /// leave those unreadable for good.
    fn key_to_save_with(&self) -> Result<String, SecretError> {
        loop {
            let (current, in_use) = self
                .with(true, |conn| key_in_use(conn))?
                .expect("the file is made");
            let provided = self.source.provided()?;
            let given = provided.is_some();
            let key = match provided {
                Some(key) if current.as_deref() == Some(&key.id()) => return Ok(key.id()),
                Some(_) if in_use => return Err(SecretError::OtherKey),
                Some(key) => key,
                None => {
                    match current.as_deref().map(|id| self.cipher(id)) {
                        Some(Ok(_)) => return Ok(current.expect("it has a cipher")),
                        Some(Err(SecretError::OtherKey)) | None if !in_use => {}
                        Some(Err(error)) => return Err(error),
                        None => return Err(SecretError::OtherKey),
                    }
                    let key = SecretKey::generate();
                    self.source.keep(&key)?;
                    key
                }
            };
            let id = key.id();
            if self.claim(&id, current.as_deref())? {
                lock(&self.keys).insert(id.clone(), XChaCha20Poly1305::new(key.bytes().into()));
                return Ok(id);
            }
            // Another process's first save came before: its key is the home's.
            if !given {
                self.source.drop_kept(&id);
            }
        }
    }

    /// Make `id` the home's key, if it is still `expected` and no secret is
    /// under it; whether it did.
    fn claim(&self, id: &str, expected: Option<&str>) -> Result<bool, SecretError> {
        self.with(true, |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            let (current, in_use) = key_in_use(&tx)?;
            if in_use || current.as_deref() != expected {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO key (one, id) VALUES (1, ?1)
                 ON CONFLICT (one) DO UPDATE SET id = excluded.id",
                [id],
            )
            .map_err(storage)?;
            tx.commit().map_err(storage)?;
            Ok(true)
        })
        .map(|claimed| claimed.expect("the file is made"))
    }

    /// Seal and save; one already there is replaced, or stays. Whether it
    /// was saved.
    fn save(&self, name: &str, value: &str, replace: bool) -> Result<bool, SecretError> {
        let key_id = self.key_to_save_with()?;
        let mut nonce = [0u8; NONCE_BYTES];
        OsRng.fill_bytes(&mut nonce);
        let sealed = self
            .cipher(&key_id)?
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &pad(value),
                    aad: &place(&key_id, name),
                },
            )
            .map_err(|_| SecretError::Storage("a secret could not be encrypted".into()))?;
        let there = if replace {
            "DO UPDATE SET key_id = excluded.key_id, nonce = excluded.nonce,
               sealed = excluded.sealed, saved_at = excluded.saved_at"
        } else {
            "DO NOTHING"
        };
        self.with(true, |conn| {
            conn.execute(
                &format!(
                    "INSERT INTO secret (name, key_id, nonce, sealed, saved_at)
                     VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
                     ON CONFLICT (name) {there}"
                ),
                params![name, key_id, nonce, sealed],
            )
            .map_err(storage)
        })
        .map(|rows| rows == Some(1))
    }
}

/// The home's key, and whether any secret is there.
fn key_in_use(conn: &Connection) -> Result<(Option<String>, bool), SecretError> {
    conn.query_row(
        "SELECT (SELECT id FROM key), EXISTS (SELECT 1 FROM secret)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .map_err(storage)
}

/// Which file a path names now.
#[cfg(unix)]
type FileId = (u64, u64);
#[cfg(unix)]
fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let file = std::fs::metadata(path).ok()?;
    Some((file.dev(), file.ino()))
}
/// An open file can't be removed elsewhere.
#[cfg(not(unix))]
type FileId = ();
#[cfg(not(unix))]
fn file_id(path: &Path) -> Option<FileId> {
    path.exists().then_some(())
}

impl SecretStore for SealedSecrets {
    fn get(&self, name: &str) -> Result<Option<String>, SecretError> {
        let row = self
            .with(false, |conn| {
                conn.query_row(
                    "SELECT key_id, nonce, sealed FROM secret WHERE name = ?1",
                    [name],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Vec<u8>>(1)?,
                            row.get::<_, Vec<u8>>(2)?,
                        ))
                    },
                )
                .optional()
                .map_err(storage)
            })?
            .flatten();
        let Some((key_id, nonce, sealed)) = row else {
            return Ok(None);
        };
        let cipher = self.cipher(&key_id)?;
        if nonce.len() != NONCE_BYTES {
            return Err(SecretError::Damaged);
        }
        let padded = cipher
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &sealed,
                    aad: &place(&key_id, name),
                },
            )
            .map_err(|_| SecretError::Damaged)?;
        unpad(&padded).map(Some)
    }

    fn set(&self, name: &str, value: &str) -> Result<(), SecretError> {
        self.save(name, value, true).map(|_| ())
    }

    fn set_new(&self, name: &str, value: &str) -> Result<bool, SecretError> {
        self.save(name, value, false)
    }

    fn delete(&self, name: &str) -> Result<(), SecretError> {
        self.with(false, |conn| {
            conn.execute("DELETE FROM secret WHERE name = ?1", [name])
                .map_err(storage)
        })
        .map(|_| ())
    }

    fn exists(&self, name: &str) -> Result<bool, SecretError> {
        Ok(self
            .with(false, |conn| {
                conn.query_row(
                    "SELECT EXISTS (SELECT 1 FROM secret WHERE name = ?1)",
                    [name],
                    |row| row.get(0),
                )
                .map_err(storage)
            })?
            .unwrap_or(false))
    }
}

/// What a sealed value is bound to: it opens nowhere else.
fn place(key_id: &str, name: &str) -> Vec<u8> {
    format!("oxplow secret {FORMAT}\0{key_id}\0{name}").into_bytes()
}

/// `value` after its length, filled up to a multiple of [`BLOCK`].
fn pad(value: &str) -> Vec<u8> {
    let mut out = (value.len() as u64).to_le_bytes().to_vec();
    out.extend_from_slice(value.as_bytes());
    out.resize(out.len().next_multiple_of(BLOCK), 0);
    out
}

fn unpad(padded: &[u8]) -> Result<String, SecretError> {
    let (len, rest) = padded.split_at_checked(8).ok_or(SecretError::Damaged)?;
    let len = u64::from_le_bytes(len.try_into().expect("eight bytes"));
    let value = usize::try_from(len)
        .ok()
        .and_then(|len| rest.get(..len))
        .ok_or(SecretError::Damaged)?;
    String::from_utf8(value.to_vec()).map_err(|_| SecretError::Damaged)
}

/// The file, made when missing: the person's alone to read (`0600`, which
/// SQLite gives its journal too).
fn open(path: &Path) -> Result<Connection, SecretError> {
    let failed = |e: std::io::Error| SecretError::Storage(e.to_string());
    if let Some(home) = path.parent() {
        std::fs::create_dir_all(home).map_err(failed)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600);
        options
            .open(path)
            .and_then(|file| file.set_permissions(std::fs::Permissions::from_mode(0o600)))
            .map_err(failed)?;
    }
    #[cfg(not(unix))]
    options.open(path).map_err(failed)?;

    let mut conn = Connection::open(path).map_err(storage)?;
    conn.busy_timeout(Duration::from_secs(10))
        .map_err(storage)?;
    // What a removed or replaced secret leaves in the file is overwritten.
    conn.pragma_update(None, "secure_delete", "ON")
        .map_err(storage)?;
    // Only a file not made yet waits for another's writing.
    if format_of(&conn)? == 0 {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        if format_of(&tx)? == 0 {
            tx.execute_batch(
                "CREATE TABLE key (
                   one INTEGER PRIMARY KEY CHECK (one = 1),
                   id TEXT NOT NULL
                 ) STRICT;
                 CREATE TABLE secret (
                   name TEXT PRIMARY KEY,
                   key_id TEXT NOT NULL,
                   nonce BLOB NOT NULL,
                   sealed BLOB NOT NULL,
                   saved_at TEXT NOT NULL
                 ) STRICT;",
            )
            .map_err(storage)?;
            tx.pragma_update(None, "user_version", FORMAT)
                .map_err(storage)?;
        }
        tx.commit().map_err(storage)?;
    }
    if format_of(&conn)? != FORMAT {
        return Err(SecretError::Storage(format!(
            "{FILE} was written by a newer oxplow"
        )));
    }
    Ok(conn)
}

fn format_of(conn: &Connection) -> Result<i64, SecretError> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(storage)
}

fn storage(error: rusqlite::Error) -> SecretError {
    SecretError::Storage(error.to_string())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The id of a key: says which one a value needs, and nothing of the key.
pub(super) fn key_id(key: &[u8; 32]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"oxplow secrets key id 1\0");
    hash.update(key);
    hex::encode(&hash.finalize()[..8])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A keychain for one test, shared by the stores that stand for several
    /// processes.
    #[derive(Clone, Default)]
    struct Keys {
        given: Option<SecretKey>,
        kept: Arc<Mutex<HashMap<String, SecretKey>>>,
        asked: Arc<std::sync::atomic::AtomicUsize>,
        locked: bool,
        /// How long the person takes to answer.
        slow: Duration,
    }

    impl KeySource for Keys {
        fn provided(&self) -> Result<Option<SecretKey>, SecretError> {
            Ok(self.given.clone())
        }
        fn kept(&self, id: &str) -> Result<Option<SecretKey>, SecretError> {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(self.slow);
            if self.locked {
                return Err(SecretError::NoKey("locked".into()));
            }
            Ok(lock(&self.kept).get(id).cloned())
        }
        fn keep(&self, key: &SecretKey) -> Result<(), SecretError> {
            if self.locked {
                return Err(SecretError::NoKey("locked".into()));
            }
            lock(&self.kept).insert(key.id(), key.clone());
            Ok(())
        }
        fn drop_kept(&self, id: &str) {
            lock(&self.kept).remove(id);
        }
    }

    fn store(home: &Path, keys: &Keys) -> SealedSecrets {
        SealedSecrets::new(home, Box::new(keys.clone()))
    }

    fn raw(home: &Path) -> Connection {
        Connection::open(home.join(FILE)).unwrap()
    }

    #[test]
    fn a_secret_round_trips_and_another_process_sees_it_at_once() {
        let home = tempfile::tempdir().unwrap();
        let keys = Keys::default();
        let (a, b) = (store(home.path(), &keys), store(home.path(), &keys));
        assert_eq!(b.get("token").unwrap(), None);
        assert!(!home.path().join(FILE).exists(), "a read makes no file");
        a.delete("token").unwrap();
        assert!(!home.path().join(FILE).exists());

        for value in ["", "s3cret", &"é".repeat(500)] {
            a.set("token", value).unwrap();
            assert_eq!(b.get("token").unwrap().as_deref(), Some(value));
        }
        assert!(b.exists("token").unwrap());
        assert!(!b.exists("other").unwrap());
        b.delete("token").unwrap();
        assert_eq!(a.get("token").unwrap(), None);
        assert_eq!(lock(&keys.kept).len(), 1, "one key");
    }

    #[test]
    fn the_key_is_asked_for_once_and_presence_needs_none() {
        let home = tempfile::tempdir().unwrap();
        let keys = Keys::default();
        store(home.path(), &keys).set("token", "s3cret").unwrap();
        let later = store(home.path(), &keys);
        assert!(later.exists("token").unwrap());
        assert_eq!(keys.asked.load(std::sync::atomic::Ordering::SeqCst), 0);
        for _ in 0..3 {
            later.get("token").unwrap();
        }
        later.set("other", "x").unwrap();
        assert_eq!(keys.asked.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// Neither the value nor that two are equal, nor a short one's length,
    /// shows in the file.
    #[test]
    fn the_file_shows_no_value() {
        let home = tempfile::tempdir().unwrap();
        let keys = Keys::default();
        let secrets = store(home.path(), &keys);
        secrets.set("a", "s3cret-value").unwrap();
        secrets.set("b", "s3cret-value").unwrap();
        secrets.set("c", "x").unwrap();
        let sealed = |name: &str| -> Vec<u8> {
            raw(home.path())
                .query_row("SELECT sealed FROM secret WHERE name = ?1", [name], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        assert_ne!(sealed("a"), sealed("b"));
        assert_eq!(sealed("a").len(), sealed("c").len());
        let before = sealed("a");
        secrets.set("a", "s3cret-value").unwrap();
        assert_ne!(sealed("a"), before, "a new nonce for each save");
        let bytes = std::fs::read(home.path().join(FILE)).unwrap();
        let key = lock(&keys.kept).values().next().unwrap().clone();
        assert!(!bytes.windows(12).any(|w| w == b"s3cret-value"));
        assert!(!bytes.windows(32).any(|w| w == key.bytes()));
    }

    /// A value is bound to its place: copied to another row, or changed, it
    /// opens nowhere.
    #[test]
    fn a_copied_or_changed_value_is_refused() {
        let home = tempfile::tempdir().unwrap();
        let secrets = store(home.path(), &Keys::default());
        secrets.set("mine", "s3cret").unwrap();
        secrets.set("theirs", "other").unwrap();
        raw(home.path())
            .execute_batch(
                "UPDATE secret SET (nonce, sealed) =
                   (SELECT nonce, sealed FROM secret WHERE name = 'mine')
                 WHERE name = 'theirs'",
            )
            .unwrap();
        assert_eq!(secrets.get("theirs"), Err(SecretError::Damaged));
        assert_eq!(secrets.get("mine").unwrap().as_deref(), Some("s3cret"));

        let mut sealed: Vec<u8> = raw(home.path())
            .query_row("SELECT sealed FROM secret WHERE name = 'mine'", [], |r| {
                r.get(0)
            })
            .unwrap();
        sealed[3] ^= 1;
        raw(home.path())
            .execute(
                "UPDATE secret SET sealed = ?1 WHERE name = 'mine'",
                [sealed],
            )
            .unwrap();
        assert_eq!(secrets.get("mine"), Err(SecretError::Damaged));
        secrets.set("mine", "again").unwrap();
        assert_eq!(secrets.get("mine").unwrap().as_deref(), Some("again"));
    }

    /// Without its key a home's secrets are neither read nor joined by one
    /// under a new key, and what is there stays.
    #[test]
    fn a_missing_or_other_key_refuses_and_never_starts_a_new_one() {
        let home = tempfile::tempdir().unwrap();
        let keys = Keys::default();
        store(home.path(), &keys).set("token", "s3cret").unwrap();

        let lost = store(home.path(), &Keys::default());
        let given = store(
            home.path(),
            &Keys {
                given: Some(SecretKey::generate()),
                ..keys.clone()
            },
        );
        for other in [&lost, &given] {
            assert_eq!(other.get("token"), Err(SecretError::OtherKey));
            assert_eq!(other.set("new", "x"), Err(SecretError::OtherKey));
            assert!(other.exists("token").unwrap());
        }
        let locked = store(
            home.path(),
            &Keys {
                locked: true,
                ..Keys::default()
            },
        );
        assert!(matches!(locked.get("token"), Err(SecretError::NoKey(_))));
        assert!(matches!(locked.set("new", "x"), Err(SecretError::NoKey(_))));
        assert_eq!(
            store(home.path(), &keys).get("token").unwrap().as_deref(),
            Some("s3cret")
        );
        // With none left under the lost key, a new one may start.
        lost.delete("token").unwrap();
        lost.set("new", "x").unwrap();
        assert_eq!(lost.get("new").unwrap().as_deref(), Some("x"));
    }

    #[test]
    fn a_key_that_cannot_be_kept_saves_nothing() {
        let home = tempfile::tempdir().unwrap();
        let locked = store(
            home.path(),
            &Keys {
                locked: true,
                ..Keys::default()
            },
        );
        assert!(matches!(locked.set("a", "x"), Err(SecretError::NoKey(_))));
        assert!(!locked.exists("a").unwrap());
    }

    /// Several processes save their first secret at once: one key is made,
    /// and each reads what the others saved.
    #[test]
    fn first_saves_at_once_make_one_key() {
        let home = tempfile::tempdir().unwrap();
        let keys = Keys::default();
        let start = std::sync::Barrier::new(6);
        std::thread::scope(|s| {
            for i in 0..6 {
                let (home, keys, start) = (home.path(), &keys, &start);
                s.spawn(move || {
                    let secrets = store(home, keys);
                    start.wait();
                    secrets.set(&format!("s{i}"), &i.to_string()).unwrap();
                });
            }
        });
        assert_eq!(lock(&keys.kept).len(), 1);
        let reader = store(home.path(), &keys);
        for i in 0..6 {
            assert_eq!(reader.get(&format!("s{i}")).unwrap(), Some(i.to_string()));
        }
    }

    /// While the keychain waits for the person, whether a secret is set is
    /// still answered, here and in another process.
    #[test]
    fn presence_does_not_wait_for_the_key() {
        let home = tempfile::tempdir().unwrap();
        let keys = Keys::default();
        store(home.path(), &keys).set("token", "s3cret").unwrap();
        let slow = Keys {
            slow: Duration::from_secs(3),
            asked: Default::default(),
            ..keys
        };
        let here = store(home.path(), &slow);
        std::thread::scope(|s| {
            s.spawn(|| here.set("other", "x").unwrap());
            while slow.asked.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                std::thread::yield_now();
            }
            let asked = std::time::Instant::now();
            assert!(here.exists("token").unwrap());
            assert!(store(home.path(), &slow).exists("token").unwrap());
            assert!(asked.elapsed() < Duration::from_secs(2));
        });
        assert!(here.exists("other").unwrap());
    }

    #[test]
    fn a_new_secret_never_replaces_one() {
        let home = tempfile::tempdir().unwrap();
        let secrets = store(home.path(), &Keys::default());
        assert!(secrets.set_new("token", "first").unwrap());
        assert!(!secrets.set_new("token", "second").unwrap());
        assert_eq!(secrets.get("token").unwrap().as_deref(), Some("first"));
    }

    /// The file removed while oxplow runs, as a person without the key is
    /// told to do: every process goes on with the one made next.
    #[cfg(unix)]
    #[test]
    fn a_removed_file_is_gone_for_every_process() {
        let home = tempfile::tempdir().unwrap();
        let keys = Keys::default();
        let (a, b) = (store(home.path(), &keys), store(home.path(), &keys));
        a.set("token", "old").unwrap();
        assert!(b.exists("token").unwrap());
        // Held, so the next file can't get its number.
        let _old = std::fs::File::open(home.path().join(FILE)).unwrap();
        std::fs::remove_file(home.path().join(FILE)).unwrap();
        a.set("other", "new").unwrap();
        assert!(!b.exists("token").unwrap());
        assert_eq!(b.get("other").unwrap().as_deref(), Some("new"));
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_the_persons_alone() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        store(home.path(), &Keys::default())
            .set("token", "s3cret")
            .unwrap();
        let mode = std::fs::metadata(home.path().join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_newer_files_format_is_refused() {
        let home = tempfile::tempdir().unwrap();
        raw(home.path())
            .pragma_update(None, "user_version", FORMAT + 1)
            .unwrap();
        let error = store(home.path(), &Keys::default()).get("a").unwrap_err();
        assert!(error.to_string().contains("newer oxplow"), "{error}");
    }
}
