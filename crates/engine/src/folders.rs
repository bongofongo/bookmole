//! Expands a list of files and folders into book files by reading directory listings only; no file
//! is opened.
//! Walks are bounded and report what they cut off; calibre libraries (folders holding
//! `metadata.db`) are reported, never walked.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::calibre::is_calibre_library;

/// The files a walk returns and an import takes, by extension, compared case-insensitively:
/// PDF and EPUB (Kobo's `kepub` too), which are read; Kindle's (`mobi`, `prc`, `azw`, `azw3`,
/// `kfx`), DjVu (`djvu`, `djv`), FictionBook (`fb2`), Microsoft Reader (`lit`) and comic book
/// archives (`cbz`, `cbr`), which are kept and not read, so they come in unidentified. A file
/// picker offers the same list.
pub const BOOK_EXTENSIONS: &[&str] = &[
    "pdf", "epub", "kepub", "mobi", "prc", "azw", "azw3", "kfx", "djvu", "djv", "fb2", "lit",
    "cbz", "cbr",
];

/// What a reader calls the files of `ext`, one of [`BOOK_EXTENSIONS`].
fn kind_of_book_file(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "pdf" => "a PDF",
        "epub" | "kepub" => "an EPUB",
        "mobi" | "prc" | "azw" | "azw3" | "kfx" => "a Kindle book",
        "djvu" | "djv" => "a DjVu",
        "fb2" => "an FB2",
        "lit" => "a LIT",
        "cbz" | "cbr" => "a comic book",
        _ => return None,
    })
}

/// The files an import takes, each kind with its extensions: every one of [`BOOK_EXTENSIONS`].
fn book_files_taken() -> String {
    let mut kinds: Vec<(String, Vec<String>)> = Vec::new();
    for ext in BOOK_EXTENSIONS {
        let kind = kind_of_book_file(ext).map_or_else(|| format!("a .{ext} file"), str::to_owned);
        match kinds.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, exts)) => exts.push(format!(".{ext}")),
            None => kinds.push((kind, vec![format!(".{ext}")])),
        }
    }
    let mut said: Vec<String> = kinds
        .into_iter()
        .map(|(kind, exts)| format!("{kind} ({})", exts.join(", ")))
        .collect();
    let last = said.pop().unwrap_or_default();
    if said.is_empty() {
        last
    } else {
        format!("{} or {last}", said.join(", "))
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// What an import that refuses `path` says: which file it is, and the files it takes.
pub fn not_a_book_file(path: &Path) -> String {
    let what = match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => format!("a .{ext} file"),
        _ => "a file with no extension".to_owned(),
    };
    format!(
        "{} is {what}, which is not added: an item comes from {}",
        file_name(path),
        book_files_taken()
    )
}

/// What an import that refuses the empty file at `path` says.
pub fn empty_book_file(path: &Path) -> String {
    format!(
        "{} is empty, so it is not added: a file still being downloaded or copied can be added \
         once it is whole",
        file_name(path)
    )
}

/// Folder depth read; the chosen folder is depth 0, so calibre's `Author/Title/book.epub` fits.
pub const MAX_DEPTH: usize = 4;

pub const MAX_FILES: usize = 5000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExpandedPaths {
    /// Every non-folder input as given plus every book found, in walk order, no path twice.
    pub files: Vec<PathBuf>,
    pub calibre_libraries: Vec<PathBuf>,
    pub skipped: SkippedEntries,
    /// `Some(limit)` when the walk stopped at `limit`; what lay beyond was not looked at.
    pub cut_off_at: Option<usize>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SkippedEntries {
    pub hidden: usize,
    pub not_books: usize,
    pub linked_folders: usize,
    pub too_deep: usize,
    pub unreadable: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Bounds {
    pub depth: usize,
    pub files: usize,
}

impl Bounds {
    pub(crate) const SHIPPED: Bounds = Bounds {
        depth: MAX_DEPTH,
        files: MAX_FILES,
    };
}

pub fn is_book_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| BOOK_EXTENSIONS.iter().any(|b| b.eq_ignore_ascii_case(e)))
}

/// Blocking; the facade runs it off the runtime.
pub(crate) fn expand(paths: &[PathBuf], bounds: Bounds) -> ExpandedPaths {
    let mut walk = Walk {
        bounds,
        out: ExpandedPaths::default(),
        seen: HashSet::new(),
    };
    for path in paths {
        if walk.out.cut_off_at.is_some() {
            break;
        }
        // A link to a folder is followed when the caller named it; only links met inside a walk are not.
        if fs::metadata(path).is_ok_and(|m| m.is_dir()) {
            walk.folder(path, 0);
        } else {
            walk.take(path.clone());
        }
    }
    walk.out
}

struct Walk {
    bounds: Bounds,
    out: ExpandedPaths,
    seen: HashSet<PathBuf>,
}

impl Walk {
    fn take(&mut self, path: PathBuf) {
        if self.seen.contains(&path) {
            return;
        }
        if self.out.files.len() >= self.bounds.files {
            self.out.cut_off_at = Some(self.bounds.files);
            return;
        }
        self.seen.insert(path.clone());
        self.out.files.push(path);
    }

    fn folder(&mut self, dir: &Path, depth: usize) {
        if is_calibre_library(dir) {
            if !self.out.calibre_libraries.iter().any(|c| c == dir) {
                self.out.calibre_libraries.push(dir.to_path_buf());
            }
            return;
        }
        let Ok(listing) = fs::read_dir(dir) else {
            self.out.skipped.unreadable += 1;
            return;
        };
        let mut entries: Vec<fs::DirEntry> = Vec::new();
        for entry in listing {
            match entry {
                Ok(e) => entries.push(e),
                Err(_) => self.out.skipped.unreadable += 1,
            }
        }
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if self.out.cut_off_at.is_some() {
                return;
            }
            let path = entry.path();
            if entry.file_name().to_string_lossy().starts_with('.') {
                self.out.skipped.hidden += 1;
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                self.out.skipped.unreadable += 1;
                continue;
            };
            // A link to a file is that file; a link to a folder is not followed.
            let (is_dir, is_file) = if kind.is_symlink() {
                match fs::metadata(&path) {
                    Ok(m) if m.is_dir() => {
                        self.out.skipped.linked_folders += 1;
                        continue;
                    }
                    Ok(m) => (false, m.is_file()),
                    Err(_) => {
                        self.out.skipped.unreadable += 1;
                        continue;
                    }
                }
            } else {
                (kind.is_dir(), kind.is_file())
            };
            if is_dir {
                if depth + 1 > self.bounds.depth {
                    self.out.skipped.too_deep += 1;
                } else {
                    self.folder(&path, depth + 1);
                }
            } else if is_file && is_book_file(&path) {
                self.take(path);
            } else {
                self.out.skipped.not_books += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The refusal names every extension an import takes, each with what a reader calls it, and
    /// says of a file with none that it has none.
    #[test]
    fn a_refusal_lists_every_file_taken() {
        let said = not_a_book_file(Path::new("/books/Middlemarch notes.txt"));
        assert!(
            said.starts_with("Middlemarch notes.txt is a .txt file"),
            "{said}"
        );
        for ext in BOOK_EXTENSIONS {
            assert!(said.contains(&format!(".{ext}")), "{ext}: {said}");
            assert!(kind_of_book_file(ext).is_some(), "{ext} has no name");
        }
        assert!(said.contains("an EPUB (.epub, .kepub)"), "{said}");
        assert!(said.contains(" or a comic book (.cbz, .cbr)"), "{said}");
        assert!(
            not_a_book_file(Path::new("/books/Middlemarch")).contains("a file with no extension")
        );
    }

    fn touch(root: &Path, rel: &str) -> PathBuf {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, b"x").unwrap();
        p
    }

    fn rel(root: &Path, files: &[PathBuf]) -> Vec<String> {
        files
            .iter()
            .map(|p| {
                p.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    }

    /// A walk returns every file an import takes, whatever the case of its extension, and
    /// nothing else.
    #[test]
    fn a_walk_returns_each_format_an_import_takes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut want = Vec::new();
        for (i, ext) in BOOK_EXTENSIONS.iter().enumerate() {
            let name = format!(
                "{i:02}.{}",
                if i % 2 == 0 {
                    ext.to_uppercase()
                } else {
                    ext.to_string()
                }
            );
            touch(root, &name);
            want.push(name);
        }
        for other in ["notes.txt", "paper.docx", "cover.jpg", "book.zip", "README"] {
            touch(root, other);
        }
        let got = expand(&[root.to_path_buf()], Bounds::SHIPPED);
        assert_eq!(rel(root, &got.files), want);
        assert_eq!(got.skipped.not_books, 5);
    }

    #[test]
    fn a_folder_of_folders_comes_back_as_its_book_files_in_path_order() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(root, "b.epub");
        touch(root, "a.PDF");
        touch(root, "Austen/Emma/emma.mobi");
        touch(root, "Austen/Emma/cover.jpg");
        touch(root, "Austen/persuasion.azw3");
        touch(root, "notes.txt");
        let got = expand(&[root.to_path_buf()], Bounds::SHIPPED);
        assert_eq!(
            rel(root, &got.files),
            [
                "Austen/Emma/emma.mobi",
                "Austen/persuasion.azw3",
                "a.PDF",
                "b.epub"
            ]
        );
        assert_eq!(got.skipped.not_books, 2);
        assert_eq!(got.cut_off_at, None);
        assert!(got.calibre_libraries.is_empty());
        assert_eq!(expand(&[root.to_path_buf()], Bounds::SHIPPED), got);
    }

    #[test]
    fn a_file_passes_through_whatever_it_is_and_only_once() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let docx = touch(root, "list.docx");
        let epub = touch(root, "dir/one.epub");
        let missing = root.join("gone.epub");
        let got = expand(
            &[
                docx.clone(),
                root.join("dir"),
                epub.clone(),
                missing.clone(),
            ],
            Bounds::SHIPPED,
        );
        assert_eq!(got.files, [docx, epub, missing]);
    }

    #[test]
    fn hidden_entries_are_skipped_and_counted() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(root, ".hidden.epub");
        touch(root, ".git/x.epub");
        touch(root, "._shadow.epub");
        touch(root, "seen.epub");
        let got = expand(&[root.to_path_buf()], Bounds::SHIPPED);
        assert_eq!(rel(root, &got.files), ["seen.epub"]);
        assert_eq!(got.skipped.hidden, 3);
    }

    #[test]
    fn the_walk_stops_at_its_depth_and_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(root, "1/2/3/4/at-four.epub");
        touch(root, "1/2/3/4/5/at-five.epub");
        let got = expand(&[root.to_path_buf()], Bounds::SHIPPED);
        assert_eq!(rel(root, &got.files), ["1/2/3/4/at-four.epub"]);
        assert_eq!(got.skipped.too_deep, 1);
    }

    #[test]
    fn the_walk_stops_at_its_limit_and_says_where() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for i in 0..5 {
            touch(root, &format!("{i}.epub"));
        }
        let bounds = Bounds { depth: 4, files: 3 };
        let got = expand(&[root.to_path_buf()], bounds);
        assert_eq!(rel(root, &got.files), ["0.epub", "1.epub", "2.epub"]);
        assert_eq!(got.cut_off_at, Some(3));
        let exact = expand(&[root.to_path_buf()], Bounds { depth: 4, files: 5 });
        assert_eq!(exact.files.len(), 5);
        assert_eq!(exact.cut_off_at, None);
    }

    #[test]
    fn a_calibre_library_is_named_and_not_walked_at_any_depth() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(root, "Calibre Library/metadata.db");
        touch(root, "Calibre Library/Author/Title (1)/Title - Author.epub");
        touch(root, "loose.epub");
        let got = expand(&[root.to_path_buf()], Bounds::SHIPPED);
        assert_eq!(rel(root, &got.files), ["loose.epub"]);
        assert_eq!(got.calibre_libraries, [root.join("Calibre Library")]);
        let direct = expand(&[root.join("Calibre Library")], Bounds::SHIPPED);
        assert!(direct.files.is_empty());
        assert_eq!(direct.calibre_libraries, [root.join("Calibre Library")]);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_folder_is_not_followed_and_a_linked_file_is_read() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let real = touch(root, "real/book.epub");
        std::os::unix::fs::symlink(root, root.join("real/loop")).unwrap();
        std::os::unix::fs::symlink(&real, root.join("real/alias.epub")).unwrap();
        let got = expand(&[root.join("real")], Bounds::SHIPPED);
        assert_eq!(rel(root, &got.files), ["real/alias.epub", "real/book.epub"]);
        assert_eq!(got.skipped.linked_folders, 1);
    }

    mod props {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(24))]

            #[test]
            fn a_walk_is_bounded_sorted_and_only_books(
                files in proptest::collection::vec(
                    ("[ab]{1,2}(/[ab]{1,2}){0,5}", prop_oneof![Just("epub"), Just("txt"), Just("pdf")]),
                    0..24,
                ),
                limit in 1usize..12,
            ) {
                let tmp = tempfile::tempdir().unwrap();
                let root = tmp.path();
                for (stem, ext) in &files {
                    let p = root.join(format!("{stem}.{ext}"));
                    // A stem can name both a file and a folder; the second is not made.
                    if fs::create_dir_all(p.parent().unwrap()).is_ok() {
                        let _ = fs::write(&p, b"x");
                    }
                }
                let got = expand(&[root.to_path_buf()], Bounds { depth: 3, files: limit });
                prop_assert!(got.files.len() <= limit);
                prop_assert!(got.files.windows(2).all(|w| w[0] < w[1]), "{:?}", got.files);
                prop_assert!(got.files.iter().all(|p| is_book_file(p)));
                for p in &got.files {
                    let depth = p.strip_prefix(root).unwrap().components().count() - 1;
                    prop_assert!(depth <= 3);
                }
            }
        }
    }
}
