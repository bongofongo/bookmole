//! The book store's layout and its one path resolver.
//!
//! A file lives at `Author/Title/Title.ext` under the store's folder. Every name is made safe on
//! macOS, Linux and Windows at once: NFC, no control or format characters, no `/ \ : * ? " < > |`,
//! no leading dot, no trailing dot or space, no Windows device name, at most [`COMPONENT_MAX`]
//! bytes. Three components of that size and two separators stay under [`REL_PATH_MAX`], which
//! leaves room under Windows' 260-character path limit for a store folder of about forty
//! characters. Two paths that a case- or normalisation-insensitive disk would take for one are
//! compared by [`key`].
//!
//! A recorded path becomes a file only through [`resolve`], which refuses anything that is not
//! plain names under the store and any symbolic link below the store's folder.

use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

pub const COMPONENT_MAX: usize = 72;
pub const REL_PATH_MAX: usize = 3 * COMPONENT_MAX + 2;
pub const UNKNOWN_AUTHOR: &str = "Unknown Author";
pub const UNTITLED: &str = "Untitled";
/// Where a file is written before it is moved to its name; the only name in the store that starts
/// with a dot.
pub const INCOMING: &str = ".incoming";

/// Why a recorded path was not turned into a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Not plain names: empty, too long, `.`/`..`, a separator, a reserved name or character.
    NotPlain,
    /// A symbolic link sits between the store's folder and the file.
    Link(PathBuf),
}

/// One path component from free text; `fallback` when nothing printable is left.
pub fn component(raw: &str, fallback: &str) -> String {
    component_with_suffix(raw, fallback, "")
}

/// `raw` cut short enough that `suffix` fits after it within [`COMPONENT_MAX`].
pub fn component_with_suffix(raw: &str, fallback: &str, suffix: &str) -> String {
    let budget = COMPONENT_MAX.saturating_sub(suffix.len());
    let mut base = clean(raw, budget);
    if base.is_empty() {
        base = clean(fallback, budget);
    }
    if is_device_name(&format!("{base}{suffix}")) {
        let cut = truncate(&base, budget.saturating_sub(1));
        base = cut.trim_end_matches(['.', ' ']).to_string();
        let stem_end = base.find('.').unwrap_or(base.len());
        base.insert(stem_end, '_');
    }
    base.push_str(suffix);
    base
}

/// The folder a book's files go in: `Author/Title`, with `suffix` after the title.
pub fn book_folder(authors: &[String], title: Option<&str>, suffix: &str) -> String {
    let authors: Vec<&str> = authors
        .iter()
        .map(|a| a.trim())
        .filter(|a| !a.is_empty())
        .collect();
    let author = component(&authors.join(" & "), UNKNOWN_AUTHOR);
    let title = component_with_suffix(title.unwrap_or(""), UNTITLED, suffix);
    format!("{author}/{title}")
}

/// `Title.ext`, with `suffix` between the title and the extension. `format` is already one safe
/// lowercase word (`files::format_of`).
pub fn file_name(title: Option<&str>, suffix: &str, format: &str) -> String {
    let ext = format!(".{format}");
    let tail = format!("{suffix}{ext}");
    component_with_suffix(title.unwrap_or(""), UNTITLED, &tail)
}

/// The caseless key a disk that ignores case and normalisation gives a path.
pub fn key(rel_path: &str) -> String {
    crate::storage::path_key(rel_path)
}

/// The folder part of a relative path, as [`key`] would key it.
pub fn folder_key(rel_path: &str) -> String {
    key(rel_path.rsplit_once('/').map_or("", |(dir, _)| dir))
}

/// Whether a recorded relative path is plain names under the store: what [`resolve`] accepts
/// before it looks at the disk.
pub fn is_plain(rel_path: &str) -> bool {
    !rel_path.is_empty()
        && rel_path.len() <= REL_PATH_MAX
        && rel_path.split('/').all(is_plain_component)
}

fn is_plain_component(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && part.len() <= 255
        && !part.ends_with(['.', ' '])
        && !part.chars().any(|c| forbidden(c) || invisible(c))
        && !is_device_name(part)
}

/// The file a relative path names under `root`. Refused unless the path is plain and nothing
/// between `root` and the file is a symbolic link; `root` itself may be one, since the reader chose
/// it. Reads metadata only. Parts that do not exist yet are not checked, so call it again after
/// creating folders.
pub fn resolve(root: &Path, rel_path: &str) -> Result<PathBuf, Refusal> {
    if !is_plain(rel_path) {
        return Err(Refusal::NotPlain);
    }
    let mut path = root.to_path_buf();
    for part in rel_path.split('/') {
        path.push(part);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(Refusal::Link(path)),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Ok(root.join(rel_path))
}

fn clean(raw: &str, budget: usize) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut space = false;
    for c in raw.nfc() {
        let c = if forbidden(c) {
            if c.is_control() { ' ' } else { '_' }
        } else if invisible(c) {
            continue;
        } else {
            c
        };
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    let out = out.trim_start_matches(['.', ' ']);
    let out = truncate(out, budget);
    out.trim_end_matches(['.', ' ']).to_string()
}

/// At most `budget` bytes, cut at a character boundary and normalised again, since a cut can split
/// a base from its combining marks.
fn truncate(s: &str, budget: usize) -> String {
    if s.len() <= budget {
        return s.to_string();
    }
    let mut end = budget;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    let cut: String = s[..end].nfc().collect();
    if cut.len() <= budget {
        cut
    } else {
        truncate(&cut, budget.saturating_sub(1))
    }
}

fn forbidden(c: char) -> bool {
    c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
}

/// Zero-width and direction-changing characters, which make two names look the same or one name
/// read backwards.
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Windows reserves these in every folder, in any case, with any extension and before trailing
/// spaces.
fn is_device_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).trim_end();
    let upper = stem.to_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    ["COM", "LPT"].iter().any(|prefix| {
        upper.strip_prefix(prefix).is_some_and(|n| {
            let mut chars = n.chars();
            matches!(
                (chars.next(), chars.next()),
                (Some('0'..='9' | '¹' | '²' | '³'), None)
            )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain_everywhere(name: &str) {
        assert!(!name.is_empty(), "empty name");
        assert!(
            name.len() <= COMPONENT_MAX,
            "{name:?} is {} bytes",
            name.len()
        );
        assert!(is_plain_component(name), "{name:?} is not plain");
        assert!(!name.starts_with('.'), "{name:?} is hidden");
        assert_eq!(name, name.nfc().collect::<String>(), "{name:?} is not NFC");
    }

    #[test]
    fn a_book_gets_author_then_title() {
        assert_eq!(
            book_folder(&["George Eliot".into()], Some("Middlemarch"), ""),
            "George Eliot/Middlemarch"
        );
        assert_eq!(
            file_name(Some("Middlemarch"), "", "epub"),
            "Middlemarch.epub"
        );
    }

    #[test]
    fn several_authors_share_one_folder_name() {
        assert_eq!(
            book_folder(
                &["George Eliot".into(), " ".into(), "G. H. Lewes".into()],
                Some("Letters"),
                ""
            ),
            "George Eliot & G. H. Lewes/Letters"
        );
    }

    #[test]
    fn a_missing_author_or_title_has_a_stated_fallback() {
        assert_eq!(book_folder(&[], None, ""), "Unknown Author/Untitled");
        assert_eq!(
            book_folder(&["...".into()], Some("  \u{200B} "), ""),
            "Unknown Author/Untitled"
        );
        assert_eq!(file_name(Some("///"), "", "pdf"), "___.pdf");
        assert_eq!(file_name(Some(""), "", "pdf"), "Untitled.pdf");
    }

    #[test]
    fn separators_and_reserved_characters_become_underscores() {
        assert_eq!(component("Adam Bede: a novel", "x"), "Adam Bede_ a novel");
        assert_eq!(component("a/b\\c*d?e\"f<g>h|i", "x"), "a_b_c_d_e_f_g_h_i");
        assert_eq!(component("../../etc", "x"), "_.._etc");
    }

    #[test]
    fn control_characters_and_runs_of_space_fold_to_one_space() {
        assert_eq!(component("Silas\n\tMarner\u{7}  ", "x"), "Silas Marner");
        assert_eq!(component("Romola\u{85}\u{9F}", "x"), "Romola");
    }

    #[test]
    fn invisible_characters_are_dropped() {
        assert_eq!(
            component("Mid\u{200B}dle\u{202E}march\u{FEFF}", "x"),
            "Middlemarch"
        );
    }

    #[test]
    fn no_name_is_hidden_or_ends_in_a_dot_or_space() {
        assert_eq!(component(".hidden", "x"), "hidden");
        assert_eq!(component(". . .Felix Holt. . .", "x"), "Felix Holt");
        assert_eq!(component("..", "x"), "x");
        assert_eq!(component(".", "x"), "x");
    }

    #[test]
    fn windows_device_names_are_never_produced() {
        for name in [
            "CON", "con", "Nul", "aux", "PRN", "COM1", "com9", "LPT1", "lpt0", "COM¹", "CONIN$",
            "conout$",
        ] {
            let got = component(name, "x");
            assert!(!is_device_name(&got), "{name} -> {got}");
            assert_eq!(got, format!("{name}_"));
        }
        assert_eq!(component("Nul. A Story", "x"), "Nul_. A Story");
        assert_eq!(file_name(Some("con"), "", "epub"), "con_.epub");
        assert_eq!(component("COM10", "x"), "COM10");
        assert_eq!(component("Console", "x"), "Console");
    }

    #[test]
    fn unicode_is_stored_composed() {
        let decomposed = "Cafe\u{301}";
        assert_eq!(component(decomposed, "x"), "Café");
        assert_eq!(key("Café/A.epub"), key("Cafe\u{301}/A.epub"));
    }

    #[test]
    fn names_that_differ_only_by_case_share_a_key() {
        assert_eq!(
            key("George Eliot/Middlemarch"),
            key("GEORGE ELIOT/middlemarch")
        );
        assert_eq!(key("Straße"), key("STRASSE"));
        assert_ne!(key("George Eliot/Middlemarch"), key("George Eliot/Romola"));
        assert_eq!(
            folder_key("George Eliot/Middlemarch/Middlemarch.epub"),
            key("george eliot/MIDDLEMARCH")
        );
    }

    #[test]
    fn a_long_title_is_cut_at_a_character_and_keeps_its_suffix() {
        let long = "Scènes de la vie cléricale ".repeat(10);
        let folder = component_with_suffix(&long, UNTITLED, " (42)");
        assert!(folder.len() <= COMPONENT_MAX, "{}", folder.len());
        assert!(folder.ends_with(" (42)"), "{folder}");
        let name = file_name(Some(&long), " (ab12cd34)", "epub");
        assert!(name.len() <= COMPONENT_MAX);
        assert!(name.ends_with(" (ab12cd34).epub"), "{name}");
        plain_everywhere(&name);
        let wide = "中".repeat(100);
        let cut = component(&wide, "x");
        assert!(cut.len() <= COMPONENT_MAX && cut.chars().all(|c| c == '中'));
    }

    #[test]
    fn the_longest_path_fits_the_overall_limit() {
        let long = "x".repeat(1000);
        let rel = format!(
            "{}/{}",
            book_folder(std::slice::from_ref(&long), Some(&long), " (999999999)"),
            file_name(Some(&long), " (ab12cd34)", "epub")
        );
        assert!(rel.len() <= REL_PATH_MAX, "{}", rel.len());
        assert!(is_plain(&rel));
    }

    #[test]
    fn only_plain_paths_resolve() {
        let root = Path::new("/store");
        for bad in [
            "",
            "/etc/passwd",
            "../outside.epub",
            "a/../../b.epub",
            "a//b.epub",
            "a/./b.epub",
            "a\\b.epub",
            "C:/b.epub",
            "a/CON",
            "a/b.epub.",
            "a/b ",
            "a/b\u{0}.epub",
        ] {
            assert_eq!(resolve(root, bad), Err(Refusal::NotPlain), "{bad:?}");
        }
        assert!(!is_plain(&"a/".repeat(200)));
        assert_eq!(
            resolve(root, "George Eliot/Middlemarch/Middlemarch.epub"),
            Ok(PathBuf::from(
                "/store/George Eliot/Middlemarch/Middlemarch.epub"
            ))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_below_the_store_is_refused_and_the_store_itself_may_be_one() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.epub"), b"x").unwrap();
        let real = tmp.path().join("real-store");
        std::fs::create_dir_all(real.join("George Eliot")).unwrap();
        std::os::unix::fs::symlink(&outside, real.join("George Eliot/Middlemarch")).unwrap();
        std::os::unix::fs::symlink(
            outside.join("secret.epub"),
            real.join("George Eliot/x.epub"),
        )
        .unwrap();

        assert!(matches!(
            resolve(&real, "George Eliot/Middlemarch/secret.epub"),
            Err(Refusal::Link(_))
        ));
        assert!(matches!(
            resolve(&real, "George Eliot/x.epub"),
            Err(Refusal::Link(_))
        ));

        let linked_root = tmp.path().join("linked-store");
        std::os::unix::fs::symlink(&real, &linked_root).unwrap();
        std::fs::create_dir_all(real.join("George Eliot/Romola")).unwrap();
        assert!(resolve(&linked_root, "George Eliot/Romola/Romola.epub").is_ok());
    }

    mod props {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn any_text_makes_a_name_every_platform_holds(raw in ".{0,300}") {
                let name = component(&raw, UNTITLED);
                plain_everywhere(&name);
                prop_assert!(!is_device_name(&name));
            }

            #[test]
            fn any_book_makes_a_plain_path_inside_the_store(
                authors in prop::collection::vec(".{0,80}", 0..4),
                title in proptest::option::of(".{0,300}"),
                id in 0i64..i64::MAX,
            ) {
                let folder = book_folder(&authors, title.as_deref(), &format!(" ({id})"));
                let rel = format!("{folder}/{}", file_name(title.as_deref(), " (0123abcd)", "epub"));
                prop_assert!(is_plain(&rel), "{rel:?}");
                prop_assert_eq!(rel.split('/').count(), 3);
                for part in rel.split('/') {
                    plain_everywhere(part);
                }
                let resolved = resolve(Path::new("/store"), &rel).unwrap();
                prop_assert!(resolved.starts_with("/store"));
                prop_assert_eq!(resolved.components().count(), 5);
            }

            #[test]
            fn cleaning_is_idempotent(raw in ".{0,200}") {
                let once = component(&raw, UNTITLED);
                prop_assert_eq!(component(&once, UNTITLED), once);
            }
        }
    }
}
