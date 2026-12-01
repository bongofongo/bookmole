use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct EngineConfig {
    pub db_url: String,
    pub images_dir: PathBuf,
    pub vault_dir: PathBuf,
    /// Content-addressed: `<files_dir>/<ab>/<sha256>.<ext>`. Not beside the vault, which is the
    /// user's to edit and sync.
    pub files_dir: PathBuf,
    /// The book store's folder when the reader has chosen none: beside the vault, as readable
    /// folders. Made when the first file is added, never on open.
    pub books_dir: PathBuf,
    /// Under the data root, not `$XDG_STATE_HOME`, so a sandbox run with `--data-dir` logs into the
    /// sandbox.
    pub log_dir: PathBuf,
    /// Files written for other software (the Anki export). Beside the vault, not in it, or exports
    /// show up as notes.
    pub exports_dir: PathBuf,
    /// The synced library's credentials and server, kept out of the database so a copy of it
    /// carries no secret.
    pub sync_identity: PathBuf,
    /// Without a key Google Books is not asked at all: keyless requests are refused with a 429.
    pub google_api_key: Option<String>,
    /// Searched before `PATH` and the known install dirs; lets tests use fake binaries without
    /// mutating `PATH`.
    pub calibre_bin_dir: Option<PathBuf>,
    /// Keep this device's sync secrets in the system keychain where there is one, rather than in
    /// the 0600 identity file. Off unless a frontend turns it on (see [`system_keychain_wanted`]),
    /// so a library opened by a test never touches the reader's keychain.
    pub system_keychain: bool,
}

/// Whether a frontend should keep sync secrets in the system keychain: yes, unless
/// `BOOKMOLE_KEYCHAIN` is `off`, as for a test that starts a binary, or a system whose keychain
/// should not be used.
pub fn system_keychain_wanted() -> bool {
    std::env::var("BOOKMOLE_KEYCHAIN").map_or(true, |v| !v.trim().eq_ignore_ascii_case("off"))
}

impl EngineConfig {
    pub fn rooted_at(data_root: impl Into<PathBuf>) -> Self {
        let root: PathBuf = data_root.into();
        let db_url = format!("sqlite://{}", root.join("database/app.db").display());
        Self::laid_out(&root, db_url, std::env::var("GOOGLE_BOOKS_API_KEY").ok())
    }

    /// `rooted_at`'s directories over an in-memory database, with nothing read from the
    /// environment: no Google Books key, no calibre directory.
    pub fn in_memory(data_root: impl Into<PathBuf>) -> Self {
        Self::laid_out(&data_root.into(), "sqlite::memory:".into(), None)
    }

    fn laid_out(root: &Path, db_url: String, google_api_key: Option<String>) -> Self {
        EngineConfig {
            db_url,
            images_dir: root.join("database/images"),
            files_dir: root.join("database/files"),
            vault_dir: root.join("vault"),
            books_dir: root.join("books"),
            log_dir: root.join("logs"),
            exports_dir: root.join("exports"),
            sync_identity: root.join(crate::sync::identity::FILE_NAME),
            google_api_key,
            calibre_bin_dir: None,
            system_keychain: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rooted_at_puts_everything_under_the_given_root() {
        let c = EngineConfig::rooted_at("/tmp/rb");
        assert_eq!(c.db_url, "sqlite:///tmp/rb/database/app.db");
        assert_eq!(c.images_dir, PathBuf::from("/tmp/rb/database/images"));
        assert_eq!(c.files_dir, PathBuf::from("/tmp/rb/database/files"));
        assert_eq!(c.vault_dir, PathBuf::from("/tmp/rb/vault"));
        assert_eq!(c.log_dir, PathBuf::from("/tmp/rb/logs"));
        assert_eq!(c.exports_dir, PathBuf::from("/tmp/rb/exports"));
        assert_eq!(c.sync_identity, PathBuf::from("/tmp/rb/sync-identity"));
    }

    #[test]
    fn in_memory_keeps_the_layout_and_reads_no_key() {
        let c = EngineConfig::in_memory("/tmp/rb");
        let r = EngineConfig::rooted_at("/tmp/rb");
        assert_eq!(c.db_url, "sqlite::memory:");
        assert_eq!(c.google_api_key, None);
        assert_eq!(c.calibre_bin_dir, None);
        assert_eq!(
            (
                c.images_dir,
                c.files_dir,
                c.vault_dir,
                c.log_dir,
                c.exports_dir
            ),
            (
                r.images_dir,
                r.files_dir,
                r.vault_dir,
                r.log_dir,
                r.exports_dir
            )
        );
    }

    #[test]
    fn a_relative_root_stays_relative() {
        let c = EngineConfig::rooted_at(".");
        assert_eq!(c.db_url, "sqlite://./database/app.db");
        assert_eq!(c.log_dir, PathBuf::from("./logs"));
    }
}
