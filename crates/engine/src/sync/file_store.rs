//! The book store as the sync kernel's store of files. An upload reads a file this device holds
//! at its recorded path; a download is assembled in a partial file in the store's `.incoming/`
//! and, once the kernel has checked it whole, placed as a book's copy by the store's own rules:
//! at the path the book plans, never over another file.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use fongo_sync_client::protocol::FileRef;
use fongo_sync_client::{FileReader, FileStore, PartialFile, PartialToken, StoreError};

use crate::book_store::{self, OpenStore, Presence, StoreLocation};
use crate::error::Result;
use crate::storage::{Storage, StoreFile, sha256_hex};
use crate::store_fs::{self, Kind};

pub(crate) struct BookFiles {
    storage: Storage,
    location: StoreLocation,
    /// The record this run's fetch asked for, placed first when the download finishes.
    asked: Option<i64>,
}

pub(super) fn store_error(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> StoreError {
    StoreError::new(e)
}

/// One accept at a time in this process: two runs finishing one file must not both place it.
pub(super) fn accepting() -> &'static tokio::sync::Mutex<()> {
    static ACCEPTING: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    ACCEPTING.get_or_init(|| tokio::sync::Mutex::new(()))
}

pub(super) async fn blocking<R: Send + 'static>(
    f: impl FnOnce() -> std::io::Result<R> + Send + 'static,
) -> std::result::Result<R, StoreError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(store_error)?
        .map_err(store_error)
}

impl BookFiles {
    pub(crate) fn new(storage: Storage, location: StoreLocation, asked: Option<i64>) -> BookFiles {
        BookFiles {
            storage,
            location,
            asked,
        }
    }

    /// The bytes of `file` from a record this device holds, opened.
    async fn held(&self, file: &FileRef) -> Result<Option<std::fs::File>> {
        let records = self.storage.store_files_of(file).await?;
        if records.iter().all(|r| r.place.is_none()) {
            return Ok(None);
        }
        let store = book_store::open_for_read(&self.storage, &self.location).await?;
        Ok(records
            .iter()
            .find_map(|r| book_store::open_recorded(&store, r)))
    }

    /// The record a download of `file` is placed as: one asked for on this device and not held
    /// here, the one this run's fetch asked for first. A record nobody asked for here is never
    /// given a file.
    async fn target(&self, file: &FileRef) -> Result<Option<StoreFile>> {
        let sha256 = sha256_hex(&file.hash);
        let (root, state) = (&self.location.root, self.location.state);
        let mut asked: Vec<StoreFile> = self
            .storage
            .asked_store_files()
            .await?
            .into_iter()
            .filter(|r| {
                r.sha256 == sha256
                    && u64::try_from(r.size).ok() == Some(file.size)
                    && r.book_id.is_some()
                    && r.content.is_some()
                    && book_store::presence(root, state, r) != Presence::Present
            })
            .collect();
        if let Some(i) = asked.iter().position(|r| Some(r.id) == self.asked) {
            return Ok(Some(asked.swap_remove(i)));
        }
        Ok(asked.into_iter().next())
    }

    /// The record verified bytes nobody here still asks for are kept as, so the download ends
    /// and nothing fetches them again: the first of a book, else the first of any.
    async fn unasked(&self, file: &FileRef) -> Result<Option<StoreFile>> {
        let records = self.storage.store_files_of(file).await?;
        let first_of_a_book = records.iter().find(|r| r.book_id.is_some()).cloned();
        Ok(first_of_a_book.or_else(|| records.into_iter().next()))
    }

    fn partial_name(store: &OpenStore, file: &FileRef, token: &PartialToken) -> String {
        store.partial_name(&sha256_hex(&file.hash), &token.to_hex())
    }

    /// Removes the partial file `name`, when it is a regular file no process is writing.
    fn remove_partial(store: &OpenStore, name: &str) -> Result<()> {
        let Ok(incoming) = store.incoming(false) else {
            return Ok(());
        };
        if let Some(stat) = incoming.stat(name)?
            && stat.kind == Kind::File
        {
            store_fs::remove_listed(&incoming, name, stat.id)?;
        }
        Ok(())
    }
}

impl BookFiles {
    /// Whether `token`'s partial file of `file` is in the store's `.incoming/`.
    async fn has_partial(&self, file: &FileRef, token: &PartialToken) -> bool {
        let Ok(store) = book_store::open_for_read(&self.storage, &self.location).await else {
            return false;
        };
        let name = Self::partial_name(&store, file, token);
        store
            .incoming(false)
            .ok()
            .and_then(|d| d.stat(&name).ok().flatten())
            .is_some_and(|s| s.kind == Kind::File)
    }

    /// Whether a book's file record names `file`.
    async fn names(&self, file: &FileRef) -> Result<bool> {
        Ok(!self.storage.store_files_of(file).await?.is_empty())
    }
}

/// Where a file's bytes go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Books,
    Covers,
}

/// The one store the kernel takes, over every kind of file sync carries: book files in the book
/// store (where this device keeps them there and its folder can be used now) and covers in the
/// covers folder. A content is held once every store whose records name it holds it: one a
/// book's file record and a cover both name is held only when it is in both places. A download
/// goes where a partial file of its token already is, so that a resumed download stays in one
/// place; otherwise to the book store when a book's file record names it, else to the covers
/// folder when a cover names it, and otherwise nowhere. Accepted in the book store, a content a
/// cover also names is copied to the covers folder through the covers' own checks.
///
/// Without the book store, a book file is answered "not now", whether or not a cover names it too:
/// the kernel then leaves it due, neither tried again in the run nor set aside, and the first run
/// once the store is back takes it up.
pub(crate) struct LibraryFiles {
    pub(crate) books: Option<BookFiles>,
    pub(crate) covers: super::cover_store::CoverFiles,
    /// The files books' file records name.
    pub(crate) book_files: HashSet<FileRef>,
    #[cfg(test)]
    pub(crate) answered_away: Arc<std::sync::atomic::AtomicUsize>,
}

impl LibraryFiles {
    fn waits(&self, file: &FileRef) -> std::result::Result<(), StoreError> {
        if self.books.is_none() && self.book_files.contains(file) {
            #[cfg(test)]
            self.answered_away
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Err(StoreError::not_now("the book store cannot be used now"));
        }
        Ok(())
    }

    async fn route(
        &self,
        file: &FileRef,
        token: &PartialToken,
    ) -> std::result::Result<Route, StoreError> {
        self.waits(file)?;
        if self.covers.has_partial(file, token) {
            return Ok(Route::Covers);
        }
        if let Some(books) = &self.books
            && (books.has_partial(file, token).await
                || books.names(file).await.map_err(store_error)?)
        {
            return Ok(Route::Books);
        }
        if self.covers.names(file).await.map_err(store_error)? {
            return Ok(Route::Covers);
        }
        Err(store_error("nothing on this device names this file"))
    }

    fn books(&self) -> std::result::Result<&BookFiles, StoreError> {
        self.books
            .as_ref()
            .ok_or_else(|| store_error("the book store cannot be used now"))
    }
}

impl FileStore for LibraryFiles {
    type Reader = Reader;
    type Partial = Partial;

    async fn open(&self, file: &FileRef) -> std::result::Result<Option<Reader>, StoreError> {
        self.waits(file)?;
        let Some(books) = &self.books else {
            return self.covers.open(file).await;
        };
        let as_book = books.open(file).await?;
        if !self.covers.names(file).await.map_err(store_error)? {
            return match as_book {
                Some(reader) => Ok(Some(reader)),
                None => self.covers.open(file).await,
            };
        }
        let as_cover = self.covers.open(file).await?;
        if !books.names(file).await.map_err(store_error)? {
            return Ok(as_cover.or(as_book));
        }
        Ok(as_book.and(as_cover))
    }

    async fn partial(
        &self,
        file: &FileRef,
        token: &PartialToken,
    ) -> std::result::Result<Partial, StoreError> {
        match self.route(file, token).await? {
            Route::Books => self.books()?.partial(file, token).await,
            Route::Covers => self.covers.partial(file, token).await,
        }
    }

    async fn accept(
        &self,
        file: &FileRef,
        token: &PartialToken,
    ) -> std::result::Result<(), StoreError> {
        let route = match self.route(file, token).await {
            Ok(route) => route,
            Err(_) if self.open(file).await?.is_some() => return Ok(()),
            Err(e) => return Err(e),
        };
        match route {
            Route::Books => {
                let books = self.books()?;
                books.accept(file, token).await?;
                if self.covers.names(file).await.map_err(store_error)?
                    && self.covers.held(file).await.map_err(store_error)?.is_none()
                    && let Some(source) = books.held(file).await.map_err(store_error)?
                {
                    self.covers.take_from(file, token, source).await?;
                }
                Ok(())
            }
            Route::Covers => self.covers.accept(file, token).await,
        }
    }

    async fn discard(
        &self,
        file: &FileRef,
        token: &PartialToken,
    ) -> std::result::Result<(), StoreError> {
        if let Some(books) = &self.books {
            books.discard(file, token).await?;
        }
        self.covers.discard(file, token).await
    }
}

impl FileStore for BookFiles {
    type Reader = Reader;
    type Partial = Partial;

    async fn open(&self, file: &FileRef) -> std::result::Result<Option<Reader>, StoreError> {
        Ok(self
            .held(file)
            .await
            .map_err(store_error)?
            .map(|f| Reader { file: Some(f) }))
    }

    async fn partial(
        &self,
        file: &FileRef,
        token: &PartialToken,
    ) -> std::result::Result<Partial, StoreError> {
        let store = book_store::open_for_write(&self.storage, &self.location)
            .await
            .map_err(store_error)?;
        let incoming = store.incoming(true).map_err(store_error)?;
        let opened = incoming
            .open_rw(&Self::partial_name(&store, file, token))
            .map_err(store_error)?;
        let held = store_fs::hold(opened.try_clone().map_err(store_error)?);
        Ok(Partial {
            file: Arc::new(opened),
            _held: held,
        })
    }

    async fn accept(
        &self,
        file: &FileRef,
        token: &PartialToken,
    ) -> std::result::Result<(), StoreError> {
        let _turn = accepting().lock().await;
        let store = book_store::open_for_write(&self.storage, &self.location)
            .await
            .map_err(store_error)?;
        let name = Self::partial_name(&store, file, token);
        let there = store
            .incoming(false)
            .ok()
            .and_then(|d| d.stat(&name).ok().flatten())
            .is_some_and(|s| s.kind == Kind::File);
        let held = || async { self.held(file).await.map(|h| h.is_some()) };
        if !there {
            return if held().await.map_err(store_error)? {
                Ok(())
            } else {
                Err(store_error("the download's partial file is gone"))
            };
        }
        let target = match self.target(file).await.map_err(store_error)? {
            Some(target) => target,
            None if held().await.map_err(store_error)? => {
                return Self::remove_partial(&store, &name).map_err(store_error);
            }
            None => self
                .unasked(file)
                .await
                .map_err(store_error)?
                .ok_or_else(|| store_error("no record names these bytes"))?,
        };
        match book_store::place_download(&self.storage, &store, &target, &name).await {
            Ok(true) => Ok(()),
            Ok(false) => Self::remove_partial(&store, &name).map_err(store_error),
            Err(e) => {
                if held().await.map_err(store_error)? {
                    Ok(())
                } else {
                    Err(store_error(e))
                }
            }
        }
    }

    async fn discard(
        &self,
        file: &FileRef,
        token: &PartialToken,
    ) -> std::result::Result<(), StoreError> {
        let Ok(store) = book_store::open_for_read(&self.storage, &self.location).await else {
            return Ok(());
        };
        let name = Self::partial_name(&store, file, token);
        Self::remove_partial(&store, &name).map_err(store_error)
    }
}

/// A held file's bytes, read in order.
pub(crate) struct Reader {
    file: Option<std::fs::File>,
}

impl Reader {
    pub(super) fn of(file: std::fs::File) -> Reader {
        Reader { file: Some(file) }
    }
}

impl FileReader for Reader {
    async fn read(&mut self, buf: &mut [u8]) -> std::result::Result<usize, StoreError> {
        let mut file = self
            .file
            .take()
            .ok_or_else(|| store_error("the file was lost to an earlier failed read"))?;
        let len = buf.len();
        let (file, got) = tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let mut bytes = vec![0u8; len];
            let read = file.read(&mut bytes).map(|n| {
                bytes.truncate(n);
                bytes
            });
            (file, read)
        })
        .await
        .map_err(store_error)?;
        self.file = Some(file);
        let bytes = got.map_err(store_error)?;
        buf[..bytes.len()].copy_from_slice(&bytes);
        Ok(bytes.len())
    }
}

/// A download being assembled in `.incoming/`, locked for as long as it is open so the sweep of
/// stray temp files leaves it alone.
pub(crate) struct Partial {
    file: Arc<std::fs::File>,
    _held: store_fs::Held,
}

impl Partial {
    pub(super) fn of(file: Arc<std::fs::File>) -> std::io::Result<Partial> {
        let held = store_fs::hold(file.try_clone()?);
        Ok(Partial { file, _held: held })
    }
}

#[cfg(unix)]
fn read_at(file: &std::fs::File, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, at)
}

#[cfg(unix)]
fn write_all_at(file: &std::fs::File, bytes: &[u8], at: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, bytes, at)
}

#[cfg(windows)]
fn read_at(file: &std::fs::File, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, at)
}

#[cfg(windows)]
fn write_all_at(file: &std::fs::File, mut bytes: &[u8], mut at: u64) -> std::io::Result<()> {
    while !bytes.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_write(file, bytes, at)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[n..];
        at += n as u64;
    }
    Ok(())
}

impl PartialFile for Partial {
    async fn length(&mut self) -> std::result::Result<u64, StoreError> {
        let file = self.file.clone();
        blocking(move || Ok(file.metadata()?.len())).await
    }

    async fn read_at(&mut self, at: u64, buf: &mut [u8]) -> std::result::Result<usize, StoreError> {
        let file = self.file.clone();
        let len = buf.len();
        let bytes = blocking(move || {
            let mut bytes = vec![0u8; len];
            let n = read_at(&file, &mut bytes, at)?;
            bytes.truncate(n);
            Ok(bytes)
        })
        .await?;
        buf[..bytes.len()].copy_from_slice(&bytes);
        Ok(bytes.len())
    }

    async fn write_at(&mut self, at: u64, bytes: &[u8]) -> std::result::Result<(), StoreError> {
        let file = self.file.clone();
        let bytes = bytes.to_vec();
        blocking(move || write_all_at(&file, &bytes, at)).await
    }

    async fn truncate(&mut self, len: u64) -> std::result::Result<(), StoreError> {
        let file = self.file.clone();
        blocking(move || file.set_len(len)).await
    }

    async fn sync(&mut self) -> std::result::Result<(), StoreError> {
        let file = self.file.clone();
        blocking(move || file.sync_all()).await
    }
}
