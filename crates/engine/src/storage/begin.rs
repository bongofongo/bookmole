//! How the engine begins a transaction. One that writes takes the write lock when it begins, so
//! it waits for another writer in the busy handler. Begun deferred, a transaction that has read
//! fails at once as locked when it comes to write while another connection holds the lock, as
//! SQLite calls no busy handler then; and on a connection new to an FTS5 index, a write to a table
//! the index follows reads first, as the index reads its settings.

use sqlx::sqlite::{SqliteConnection, SqlitePool};
use sqlx::{Connection, Database, Sqlite, Transaction, TransactionManager};

const WRITE: &str = "BEGIN IMMEDIATE";

type Manager = <Sqlite as Database>::TransactionManager;

/// A transaction that writes.
pub(crate) async fn write(pool: &SqlitePool) -> sqlx::Result<Transaction<'static, Sqlite>> {
    pool.begin_with(WRITE).await
}

/// [`write`] on a connection already held.
pub(crate) async fn write_on(conn: &mut SqliteConnection) -> sqlx::Result<Transaction<'_, Sqlite>> {
    conn.begin_with(WRITE).await
}

/// A write within the transaction already open on the one connection of `pool`, a chunk's: a
/// savepoint of it, as the chunk took the write lock when it began.
pub(crate) async fn within(pool: &SqlitePool) -> sqlx::Result<Transaction<'static, Sqlite>> {
    pool.begin().await
}

/// [`write`] on a connection whose transactions are kept by hand, level by level, as a chunk's.
pub(crate) async fn write_by_hand(conn: &mut SqliteConnection) -> sqlx::Result<()> {
    Manager::begin(conn, Some(WRITE.into())).await
}

/// A savepoint on a connection whose transactions are kept by hand, within its write.
pub(crate) async fn savepoint_by_hand(conn: &mut SqliteConnection) -> sqlx::Result<()> {
    Manager::begin(conn, None).await
}

/// A transaction that writes nothing to the library, so it takes no write lock and waits for no
/// writer.
pub(crate) async fn read(pool: &SqlitePool) -> sqlx::Result<Transaction<'static, Sqlite>> {
    pool.begin().await
}

/// [`read`] on a connection already held.
pub(crate) async fn read_on(conn: &mut SqliteConnection) -> sqlx::Result<Transaction<'_, Sqlite>> {
    conn.begin().await
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    use regex::Regex;

    /// Where the engine's code, tests aside, begins a transaction other than through this module:
    /// a begin awaited however rustfmt splits it, `begin_with` or a `::begin(` call, SQL text that
    /// begins with `BEGIN`, or a `SAVEPOINT` sent to a pool, where it is outermost and so begins a
    /// transaction deferred. Code is a test's when a module declared `#[cfg(test)]` holds it.
    fn begun_elsewhere(src: &Path) -> Vec<String> {
        let files = rust_files(src);
        let tests = test_files(&files);
        let mut found = Vec::new();
        for path in &files {
            if tests.contains(path) || path.ends_with("storage/begin.rs") {
                continue;
            }
            let at = path.strip_prefix(src).unwrap_or(path).display().to_string();
            let text = std::fs::read_to_string(path).unwrap();
            found.extend(begins(&text).into_iter().map(|b| format!("{at}:{b}")));
        }
        found
    }

    fn rust_files(src: &Path) -> Vec<PathBuf> {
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
        files
    }

    /// The files of modules declared under `#[cfg(test)]`, and of the modules within them.
    fn test_files(files: &[PathBuf]) -> HashSet<PathBuf> {
        let declared = Regex::new(
            r"(?m)^[ \t]*((?:#\[[^\n]*\][ \t]*\n[ \t]*)*)(?:pub(?:\([^)]*\))?[ \t]+)?mod[ \t]+(\w+)[ \t]*;",
        )
        .unwrap();
        let at_path = Regex::new(r#"#\[path\s*=\s*"([^"]+)"\]"#).unwrap();
        let mut tests = HashSet::new();
        loop {
            let before = tests.len();
            for file in files {
                let text = std::fs::read_to_string(file).unwrap();
                let dir = file.parent().unwrap();
                let stem = file.file_stem().unwrap().to_string_lossy();
                let base = if ["mod", "lib", "main"].contains(&stem.as_ref()) {
                    dir.to_path_buf()
                } else {
                    dir.join(stem.as_ref())
                };
                for m in declared.captures_iter(&text) {
                    if !tests.contains(file) && !m[1].contains("#[cfg(test)]") {
                        continue;
                    }
                    let held = match at_path.captures(&m[1]) {
                        Some(path) => vec![dir.join(&path[1])],
                        None => vec![
                            base.join(format!("{}.rs", &m[2])),
                            base.join(&m[2]).join("mod.rs"),
                        ],
                    };
                    tests.extend(held);
                }
            }
            if tests.len() == before {
                return tests;
            }
        }
    }

    /// Each begin [`begun_elsewhere`] refuses in `text`, as its line and code.
    fn begins(text: &str) -> Vec<String> {
        let code_begins =
            Regex::new(r"\.\s*begin\s*\(\s*\)\s*\.\s*await\b|\bbegin_with\s*\(|::\s*begin\s*\(")
                .unwrap();
        let statement =
            r#"(?:query|query_as|query_scalar|raw_sql|execute)\s*(?:::\s*<[^()]*>\s*)?\(\s*r?#*""#;
        let sql_begins = Regex::new(&format!(
            r"(?is)\b{statement}\s*begin\b|\b{statement}\s*savepoint\b[^\x22]*\x22[^;]*?\)\s*\.\s*(?:execute|fetch\w*)\s*\([^)]*\bpool|\bpool\w*\s*(?:\(\s*\))?\s*\.\s*execute\s*\(\s*r?#*\x22\s*savepoint\b"
        ))
        .unwrap();
        let lines = outside_tests(text);
        let joined = |pick: fn(&(usize, String, String)) -> &str| {
            let mut all = String::new();
            let mut starts = Vec::new();
            for line in &lines {
                starts.push((all.len(), line.0));
                all.push_str(pick(line));
                all.push('\n');
            }
            (all, starts)
        };
        let mut found = Vec::new();
        for (pattern, (all, starts)) in [
            (&code_begins, joined(|l| &l.1)),
            (&sql_begins, joined(|l| &l.2)),
        ] {
            for m in pattern.find_iter(&all) {
                let at = starts.partition_point(|&(start, _)| start <= m.start()) - 1;
                let (line, code, _) = lines.iter().find(|l| l.0 == starts[at].1).unwrap();
                found.push((*line, code.trim().to_string()));
            }
        }
        found.sort();
        found.dedup();
        found
            .into_iter()
            .map(|(line, code)| format!("{line}: {code}"))
            .collect()
    }

    /// The lines of `text` outside `#[cfg(test)]` items, numbered from 1, without comments: with
    /// the text of string literals blanked, and with it kept.
    fn outside_tests(text: &str) -> Vec<(usize, String, String)> {
        let mut kept = Vec::new();
        let (mut in_string, mut depth, mut skipping) = (false, 0i64, false);
        // After `#[cfg(test)]`: `Some(false)` before the item's first line, `Some(true)` within
        // a first line spread over several, such as a signature.
        let mut marked: Option<bool> = None;
        for (i, raw) in text.lines().enumerate() {
            let with_strings = code_of(raw, &mut in_string.clone(), true);
            let code = code_of(raw, &mut in_string, false);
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
            kept.push((i + 1, code, with_strings));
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

    /// `line` without its comment, and the inside of its string literals blanked unless `keep`;
    /// `in_string` carries a literal open at the line's end to the next.
    fn code_of(line: &str, in_string: &mut bool, keep: bool) -> String {
        let chars: Vec<char> = line.chars().collect();
        let mut code = String::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if *in_string {
                if c == '\\' {
                    if keep {
                        code.extend(chars.get(i..i + 2).unwrap_or(&chars[i..]));
                    }
                    i += 2;
                    continue;
                }
                if c == '"' {
                    *in_string = false;
                    code.push('"');
                } else if keep {
                    code.push(c);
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
        let lines: Vec<String> = begins(text)
            .iter()
            .map(|b| b.split(':').next().unwrap().to_string())
            .collect();
        assert_eq!(lines, ["2", "15", "29"]);
    }

    /// Each way a transaction can be begun, in product code and in tests: a module is a test's
    /// when it is declared `#[cfg(test)]`, whatever its file is named.
    #[test]
    fn the_scan_sees_each_way_a_transaction_is_begun() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        file(
            "lib.rs",
            "mod product;\nmod restore_tests;\n#[cfg(test)]\nmod checks_tests;\n\
             #[cfg(test)]\n#[path = \"elsewhere.rs\"]\nmod probes;\n",
        );
        let product = "\
async fn w(pool: &SqlitePool, c: &mut SqliteConnection) -> Result<()> {
    let tx = pool
        .begin() // seen
        .await?;
    let tx = c.begin_with(WRITE).await?; // seen
    let tx = <SqliteConnection as Connection>::begin(c).await?; // seen
    let tx = sqlx::Acquire::begin(pool).await?; // seen
    let tx = sqlx::Transaction::begin(c, None).await?; // seen
    sqlx::query(\"BEGIN\").execute(&mut *c).await?; // seen
    sqlx::query(\"begin deferred\").execute(&mut *c).await?; // seen
    sqlx::raw_sql(\"BEGIN; UPDATE t SET x = 1; COMMIT;\").execute(&mut *c).await?; // seen
    c.execute(\"Begin\").await?; // seen
    sqlx::query(\"SAVEPOINT s\") // seen
        .execute(pool)
        .await?;
    self.pool().execute(\"SAVEPOINT s\").await?; // seen
    sqlx::query(\"SAVEPOINT s\").execute(&mut *c).await?;
    sqlx::query(\"RELEASE s\").execute(pool).await?;
    let months = span.begin();
    let s = \"pool.begin().await\";
    // pool.begin().await
    Ok(())
}
";
        file("product.rs", product);
        let begun = "async fn w(pool: &SqlitePool) {\n    let tx = pool.begin().await?;\n}\n";
        for name in ["restore_tests.rs", "checks_tests.rs", "elsewhere.rs"] {
            file(name, begun);
        }
        let mut seen: Vec<String> = product
            .lines()
            .enumerate()
            .filter(|(_, line)| line.ends_with("// seen"))
            .map(|(i, _)| format!("product.rs:{}", i + 1))
            .collect();
        seen.push("restore_tests.rs:2".into());
        let found: Vec<String> = begun_elsewhere(dir.path())
            .iter()
            .map(|f| f.split(": ").next().unwrap().to_string())
            .collect();
        assert_eq!(found, seen);
    }
}
