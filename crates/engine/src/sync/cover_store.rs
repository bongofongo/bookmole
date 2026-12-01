//! Covers sync carries, as the kernel's store of files. They live in the covers folder named by
//! their content, as every cover from a file does there. A download is assembled in the folder's
//! `.incoming/` and, once the kernel has checked it whole, placed under its content's name,
//! never over another file, and shown as the cover of each book that names it.
//!
//! A row from another device can name any content as a cover, so a cover is refused unless it
//! is one this device would have sent itself ([`crate::images::travels`]): one larger than
//! [`COVER_LIMIT`] before any byte is fetched, and bytes that are not an image within the limits
//! as they arrive. A refusal is recorded and stands, since a content never changes; such a cover
//! is never shown.
//!
//! A known limit of naming the covers a library held before covers synced: a cover taken from a
//! book file and later replaced by a download from its URL, before downloads were named apart,
//! keeps its book file's recorded origin, and is sent as the file's cover.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use fongo_sync_client::protocol::FileRef;
use fongo_sync_client::{PartialToken, StoreError};
use sha2::{Digest, Sha256};

use super::file_store::{Partial, Reader, accepting, blocking, store_error};
use crate::error::Result;
use crate::images::COVER_LIMIT;
use crate::storage::{Storage, sha256_hex, synced::shows};

const INCOMING: &str = ".incoming";
/// Other names a cover may take beside a file already holding its name: `<hash>.<n>.<ext>`.
const BESIDE: u32 = 9;

pub(crate) struct CoverFiles {
    storage: Storage,
    images_dir: PathBuf,
}

/// Whether the file at `path` holds exactly the bytes `file` names.
fn holds(path: &Path, file: &FileRef) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() != file.size {
        return false;
    }
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut hasher = Sha256::new();
    if std::io::copy(&mut f, &mut hasher).is_err() {
        return false;
    }
    hasher.finalize().as_slice() == file.hash.0
}

/// The names a cover of `sha256` with extension `ext` is placed under, in order.
fn names(sha256: &str, ext: &str) -> impl Iterator<Item = String> {
    std::iter::once(format!("{sha256}.{ext}"))
        .chain((1..=BESIDE).map(move |n| format!("{sha256}.{n}.{ext}")))
}

/// Every extension the covers folder names an image with.
fn extensions() -> Vec<&'static str> {
    let mut exts: Vec<&'static str> = image::ImageFormat::all()
        .filter_map(|f| f.extensions_str().first().copied())
        .collect();
    exts.push("img");
    exts.sort_unstable();
    exts.dedup();
    exts
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Whether a book shows the cover sync carries that it names.
pub(crate) fn shown(cover: &crate::storage::SyncedCover) -> bool {
    shows(cover.cover_path.as_deref(), &cover.reference)
}

/// The files in the covers folder named for a content, by its SHA-256 in hex, from one listing.
fn named_files(images_dir: &Path) -> std::collections::HashMap<String, Vec<PathBuf>> {
    let mut index: std::collections::HashMap<String, Vec<PathBuf>> = Default::default();
    let Ok(entries) = std::fs::read_dir(images_dir) else {
        return index;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(hash) = crate::images::named_hash(&path) {
            index.entry(hash.to_owned()).or_default().push(path);
        }
    }
    index
}

/// Removes downloads' partial files in the covers folder's `.incoming/` that have been still for
/// as long as the book store keeps its own and that no process holds, and the folder once empty.
pub(crate) fn sweep_partials(images_dir: &Path) {
    let Ok(incoming) = crate::store_fs::Dir::open_root(&images_dir.join(INCOMING)) else {
        return;
    };
    for name in incoming.names().unwrap_or_default() {
        if !name.ends_with(".part") {
            continue;
        }
        let Ok(Some(stat)) = incoming.stat(&name) else {
            continue;
        };
        let still = stat
            .modified
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age >= crate::book_store::FETCH_STRAY_AFTER);
        if stat.kind == crate::store_fs::Kind::File && still {
            crate::store_fs::remove_listed(&incoming, &name, stat.id).ok();
        }
    }
    drop(incoming);
    std::fs::remove_dir(images_dir.join(INCOMING)).ok();
}

/// Copies `from` to `to`, which must not exist yet, for a disk that cannot link files.
fn copy_new(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut out = std::fs::File::create_new(to)?;
    std::io::copy(&mut std::fs::File::open(from)?, &mut out)?;
    out.sync_all()
}

/// Places the checked bytes at `partial` in `dir` under the first of their names that is free or
/// already holds them, and never over a file holding other bytes; where it landed.
fn place(dir: &Path, partial: &Path, file: &FileRef) -> std::io::Result<PathBuf> {
    let mut head = Vec::new();
    {
        use std::io::Read;
        std::fs::File::open(partial)?
            .take(4096)
            .read_to_end(&mut head)?;
    }
    let sha256 = sha256_hex(&file.hash);
    for name in names(&sha256, crate::images::extension_of(&head)) {
        let target = dir.join(&name);
        // Neither a link nor an exclusive create ever replaces a file. A copy cut short leaves
        // bytes at the name that fail their check, so nothing shows them and the cover lands
        // beside them next time.
        let placed = match std::fs::hard_link(partial, &target) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => copy_new(partial, &target),
            linked => linked,
        };
        match placed {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if !holds(&target, file) {
                    continue;
                }
            }
            Err(e) => return Err(e),
        }
        if partial.exists() {
            std::fs::remove_file(partial)?;
        }
        sync_dir(dir)?;
        crate::images::written(&target);
        return Ok(target);
    }
    Err(std::io::Error::other(
        "every name for this cover holds another file",
    ))
}

impl CoverFiles {
    pub(crate) fn new(storage: Storage, images_dir: PathBuf) -> CoverFiles {
        CoverFiles {
            storage,
            images_dir,
        }
    }

    fn partial_path(&self, file: &FileRef, token: &PartialToken) -> PathBuf {
        self.images_dir.join(INCOMING).join(format!(
            "{}.{}.part",
            sha256_hex(&file.hash),
            token.to_hex()
        ))
    }

    pub(crate) fn has_partial(&self, file: &FileRef, token: &PartialToken) -> bool {
        self.partial_path(file, token).is_file()
    }

    /// Whether a book here names `file` as a cover sync carries, shown or not.
    pub(crate) async fn names(&self, file: &FileRef) -> Result<bool> {
        self.storage.cover_named(&file.encode()).await
    }

    /// Whether any cover in `named` has no file in the covers folder named for it: work for the
    /// kernel's runs, from one listing.
    pub(crate) fn lacks_any(&self, named: &[FileRef]) -> bool {
        let index = named_files(&self.images_dir);
        named
            .iter()
            .any(|f| !index.contains_key(&sha256_hex(&f.hash)))
    }

    /// Takes the bytes of `file`, held in another store as `source`, as the cover of the books
    /// that name it, through the same check and placing as a download.
    pub(crate) async fn take_from(
        &self,
        file: &FileRef,
        token: &PartialToken,
        source: std::fs::File,
    ) -> std::result::Result<(), StoreError> {
        let path = self.partial_path(file, token);
        blocking(move || {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut source = source;
            let mut out = std::fs::File::create(&path)?;
            std::io::copy(&mut source, &mut out)?;
            out.sync_all()
        })
        .await?;
        self.accept(file, token).await
    }

    /// Whether `file` may be a cover here at all: not larger than a cover may be, and not
    /// refused before.
    async fn acceptable(&self, file: &FileRef) -> Result<bool> {
        Ok(file.size <= COVER_LIMIT as u64 && !self.storage.cover_declined(&file.hash.0).await?)
    }

    /// A file here holding exactly the bytes `file` names, checked: a cover of a book that names
    /// them or whose file is named for them, or a file in the covers folder named for them.
    pub(crate) async fn held(&self, file: &FileRef) -> Result<Option<PathBuf>> {
        if file.size > COVER_LIMIT as u64 {
            return Ok(None);
        }
        let sha256 = sha256_hex(&file.hash);
        let mut candidates: Vec<PathBuf> = self
            .storage
            .paths_naming(&file.encode())
            .await?
            .into_iter()
            .map(PathBuf::from)
            .collect();
        for ext in extensions() {
            candidates.push(self.images_dir.join(format!("{sha256}.{ext}")));
            candidates.push(
                self.images_dir
                    .join(format!("{}{sha256}.{ext}", crate::images::DOWNLOADED)),
            );
        }
        let mut seen = std::collections::HashSet::new();
        candidates.retain(|p| seen.insert(p.clone()));
        let file = *file;
        blocking(move || {
            Ok(candidates
                .into_iter()
                .filter(|p| p.is_file())
                .find(|p| holds(p, &file)))
        })
        .await
        .map_err(|e| crate::error::EngineError::Other(e.to_string()))
    }

    /// Shows the bytes at `path`, which hold what `file` names, as the cover of every book that
    /// names `file` and does not show it yet. Whether any book shows it now.
    pub(crate) async fn show(&self, file: &FileRef, path: &Path) -> Result<bool> {
        let reference = file.encode();
        let books: Vec<i64> = self
            .storage
            .synced_covers(Some(&reference))
            .await?
            .into_iter()
            .filter(|c| !shows(c.cover_path.as_deref(), &reference))
            .map(|c| c.book_id)
            .collect();
        if books.is_empty() {
            return Ok(false);
        }
        let at = path.to_path_buf();
        let cover = tokio::task::spawn_blocking(move || crate::images::measure_stored(&at))
            .await
            .map_err(|e| crate::error::EngineError::Other(format!("measuring a cover: {e}")))??;
        let mut shown = false;
        for book in books {
            shown |= self
                .storage
                .show_synced_cover(book, &reference, &cover)
                .await?;
        }
        Ok(shown)
    }

    /// Shows each cover sync carries whose bytes are here as its book's cover, where the book
    /// shows another: one query for what books show, one listing of the covers folder, and a
    /// check of only the files named for a cover not yet shown. Whether any cover changed.
    pub(crate) async fn show_all(&self) -> Result<bool> {
        let mut waiting: Vec<Vec<u8>> = self
            .storage
            .synced_covers(None)
            .await?
            .into_iter()
            .filter(|c| !shows(c.cover_path.as_deref(), &c.reference))
            .map(|c| c.reference)
            .collect();
        waiting.sort_unstable();
        waiting.dedup();
        if waiting.is_empty() {
            return Ok(false);
        }
        let dir = self.images_dir.clone();
        let found = blocking(move || {
            let index = named_files(&dir);
            Ok(waiting
                .into_iter()
                .filter_map(|r| FileRef::decode(&r).ok())
                .filter_map(|file| {
                    let paths = index.get(&sha256_hex(&file.hash))?;
                    let path = paths.iter().find(|p| holds(p, &file))?;
                    Some((file, path.clone()))
                })
                .collect::<Vec<_>>())
        })
        .await
        .map_err(|e| crate::error::EngineError::Other(e.to_string()))?;
        let mut changed = false;
        for (file, path) in found {
            changed |= self.show(&file, &path).await?;
        }
        Ok(changed)
    }
}

impl CoverFiles {
    pub(crate) async fn open(
        &self,
        file: &FileRef,
    ) -> std::result::Result<Option<Reader>, StoreError> {
        let Some(path) = self.held(file).await.map_err(store_error)? else {
            return Ok(None);
        };
        match std::fs::File::open(path) {
            Ok(f) => Ok(Some(Reader::of(f))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(store_error(e)),
        }
    }

    /// Refuses a cover that may not be one here before the kernel fetches a byte of it: it then
    /// sets the file aside and asks again at most once a day, with one request that carries no
    /// file bytes.
    pub(crate) async fn partial(
        &self,
        file: &FileRef,
        token: &PartialToken,
    ) -> std::result::Result<Partial, StoreError> {
        if !self.acceptable(file).await.map_err(store_error)? {
            if file.size > COVER_LIMIT as u64 {
                self.storage
                    .decline_cover(&file.hash.0)
                    .await
                    .map_err(store_error)?;
            }
            return Err(store_error("this cover is refused here"));
        }
        let path = self.partial_path(file, token);
        let opened = blocking(move || {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
        })
        .await?;
        Partial::of(Arc::new(opened)).map_err(store_error)
    }

    pub(crate) async fn accept(
        &self,
        file: &FileRef,
        token: &PartialToken,
    ) -> std::result::Result<(), StoreError> {
        let _turn = accepting().lock().await;
        let partial = self.partial_path(file, token);
        let at = partial.clone();
        let image = blocking(move || {
            use std::io::Read;
            let mut bytes = Vec::new();
            match std::fs::File::open(&at) {
                Ok(f) => f.take(COVER_LIMIT as u64 + 1).read_to_end(&mut bytes)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e),
            };
            Ok(Some(crate::images::travels(&bytes)))
        })
        .await?;
        if image == Some(false) {
            return self.decline(file, partial).await;
        }
        if !partial.is_file() {
            return match self.held(file).await.map_err(store_error)? {
                Some(path) => {
                    self.show(file, &path).await.map_err(store_error)?;
                    Ok(())
                }
                None => Err(store_error("the download's partial file is gone")),
            };
        }
        let (dir, f) = (self.images_dir.clone(), *file);
        let placed = blocking(move || place(&dir, &partial, &f)).await?;
        self.show(file, &placed).await.map_err(store_error)?;
        Ok(())
    }

    /// Throws away a download that may not be a cover here and records the refusal. The kernel
    /// is told it is done, so it forgets the download; the cover is never shown.
    async fn decline(
        &self,
        file: &FileRef,
        partial: PathBuf,
    ) -> std::result::Result<(), StoreError> {
        self.storage
            .decline_cover(&file.hash.0)
            .await
            .map_err(store_error)?;
        blocking(move || match std::fs::remove_file(&partial) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        })
        .await
    }

    pub(crate) async fn discard(
        &self,
        file: &FileRef,
        token: &PartialToken,
    ) -> std::result::Result<(), StoreError> {
        let path = self.partial_path(file, token);
        blocking(move || match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_for_a_disk_that_cannot_link_never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        std::fs::write(&from, b"the cover").unwrap();
        std::fs::write(&to, b"something else").unwrap();
        let refused = copy_new(&from, &to).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&to).unwrap(), b"something else");
        std::fs::remove_file(&to).unwrap();
        copy_new(&from, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"the cover");
    }
}
