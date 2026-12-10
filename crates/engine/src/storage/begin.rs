//! How the engine begins a transaction. One that writes takes the write lock when it begins, so
//! it waits for another writer in the busy handler. Begun deferred, a transaction that has read
//! fails at once as locked when it comes to write while another connection holds the lock, as
//! SQLite calls no busy handler then; and on a connection new to an FTS5 index, a write to a table
//! the index follows reads first, as the index reads its settings.

use sqlx::sqlite::{SqliteConnection, SqlitePool};
use sqlx::{Connection, Sqlite, Transaction};

const WRITE: &str = "BEGIN IMMEDIATE";

/// A transaction that writes.
pub(crate) async fn write(pool: &SqlitePool) -> sqlx::Result<Transaction<'static, Sqlite>> {
    pool.begin_with(WRITE).await
}

/// [`write`] on a connection already held.
pub(crate) async fn write_on(conn: &mut SqliteConnection) -> sqlx::Result<Transaction<'_, Sqlite>> {
    conn.begin_with(WRITE).await
}

/// A transaction that writes nothing to the library, so it takes no write lock and waits for no
/// writer.
pub(crate) async fn read(pool: &SqlitePool) -> sqlx::Result<Transaction<'static, Sqlite>> {
    pool.begin().await
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// Where the engine's code, tests aside, begins a transaction other than through this module.
    fn begun_elsewhere(src: &Path) -> Vec<String> {
        let mut found = Vec::new();
        let mut files = Vec::new();
        let mut dirs = vec![src.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files.push(path);
                }
            }
        }
        files.sort();
        for path in files {
            let name = path.file_name().unwrap().to_string_lossy();
            if name.ends_with("_tests.rs")
                || name == "tests.rs"
                || path.ends_with("storage/begin.rs")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for (line, code) in outside_tests(&text) {
                if [".begin().await", "begin_with(", "Connection::begin("]
                    .iter()
                    .any(|begin| code.contains(begin))
                {
                    let at = path.strip_prefix(src).unwrap_or(&path).display();
                    found.push(format!("{at}:{line}: {}", code.trim()));
                }
            }
        }
        found
    }

    /// The lines of `text` outside `#[cfg(test)]` items, numbered from 1, with comments and the
    /// text of string literals blanked.
    fn outside_tests(text: &str) -> Vec<(usize, String)> {
        let mut kept = Vec::new();
        let (mut in_string, mut depth, mut skipping) = (false, 0i64, false);
        // After `#[cfg(test)]`: `Some(false)` before the item's first line, `Some(true)` within
        // a first line spread over several, such as a signature.
        let mut marked: Option<bool> = None;
        for (i, raw) in text.lines().enumerate() {
            let code = code_of(raw, &mut in_string);
            let trimmed = code.trim();
            if !skipping && marked.is_none() && trimmed == "#[cfg(test)]" {
                marked = Some(false);
                continue;
            }
            if let Some(begun) = marked {
                if !begun && (trimmed.starts_with("#[") || trimmed.is_empty()) {
                    continue;
                }
                let ends = trimmed.ends_with(';') || (!begun && trimmed.ends_with(','));
                if !code.contains('{') && ends {
                    marked = None;
                    continue;
                }
                if !code.contains('{') {
                    marked = Some(true);
                    continue;
                }
                marked = None;
                skipping = true;
                depth = 0;
            }
            if skipping {
                depth += braces(&code);
                if depth <= 0 {
                    skipping = false;
                }
                continue;
            }
            kept.push((i + 1, code));
        }
        kept
    }

    fn braces(code: &str) -> i64 {
        code.chars()
            .map(|c| match c {
                '{' => 1,
                '}' => -1,
                _ => 0,
            })
            .sum()
    }

    /// `line` with its comment and the inside of its string literals blanked; `in_string` carries
    /// a literal open at the line's end to the next.
    fn code_of(line: &str, in_string: &mut bool) -> String {
        let chars: Vec<char> = line.chars().collect();
        let mut code = String::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if *in_string {
                if c == '\\' {
                    i += 2;
                    continue;
                }
                if c == '"' {
                    *in_string = false;
                    code.push('"');
                }
                i += 1;
                continue;
            }
            match c {
                '/' if chars.get(i + 1) == Some(&'/') => break,
                '"' => {
                    *in_string = true;
                    code.push('"');
                }
                '\'' if chars.get(i + 1) == Some(&'\\') && i + 3 <= chars.len() => {
                    i += chars[i + 3..]
                        .iter()
                        .position(|&c| c == '\'')
                        .map_or(0, |p| p + 3);
                }
                '\'' if chars.get(i + 2) == Some(&'\'') => i += 2,
                _ => code.push(c),
            }
            i += 1;
        }
        code
    }

    fn src() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
    }

    #[test]
    fn every_transaction_the_engine_begins_says_whether_it_writes() {
        let found = begun_elsewhere(&src());
        assert!(
            found.is_empty(),
            "begun other than through storage::begin (write, write_on, or read when it writes \
             nothing):\n{}",
            found.join("\n")
        );
    }

    #[test]
    fn the_scan_sees_a_deferred_begin_and_skips_tests() {
        let text = "fn a(pool: &SqlitePool) {\n    let tx = pool.begin().await?;\n}\n\
                    // pool.begin().await\n\
                    fn b() {\n    let s = \"pool.begin().await {\";\n}\n\
                    #[cfg(test)]\nmod tests {\n    fn c() {\n        pool.begin().await;\n    }\n}\n\
                    fn d() {\n    conn.begin_with(\"BEGIN\").await;\n}\n\
                    #[cfg(test)]\nasync fn e(\n    storage: &Storage,\n) -> Result<()> {\n    \
                    pool.begin().await;\n}\n\
                    struct S {\n    #[cfg(test)]\n    f: u8,\n    g: u8,\n}\n\
                    fn h() {\n    pool.begin().await;\n}\n";
        let lines: Vec<usize> = outside_tests(text)
            .into_iter()
            .filter(|(_, code)| code.contains(".begin().await") || code.contains("begin_with("))
            .map(|(line, _)| line)
            .collect();
        assert_eq!(lines, [2, 15, 29]);
    }
}
