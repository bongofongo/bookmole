//! A synced row is edited with an upsert (`INSERT … ON CONFLICT DO UPDATE`), never with
//! `REPLACE`. `REPLACE` removes the row before it writes it again, so with `recursive_triggers` on
//! the kernel's capture syncs it as a removal and a creation, not as an edit. Read off the source
//! and the schema, against the tables the registry syncs.
//!
//! The scan sees a statement written out in one piece: quoted and schema-qualified names,
//! comments between its words and a string carried over a line break. It cannot see one put
//! together at run time, by concatenation or a query builder; a table named only at run time
//! (`{…}` in a format string) counts as synced.

use std::path::{Path, PathBuf};

use regex::Regex;

/// Every Rust and SQL file under `dir`, but what a build writes, vendored code and this file.
fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if path.is_dir() {
            if !name.starts_with('.') && !["target", "vendor", "node_modules"].contains(&&*name) {
                files(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs" || e == "sql")
            && !path.ends_with("sync/replace_tests.rs")
        {
            out.push(path);
        }
    }
}

fn synced_tables() -> Vec<String> {
    super::registry()
        .unwrap()
        .collections()
        .iter()
        .map(|c| c.table.to_lowercase())
        .collect()
}

/// Each statement in `text` that writes with `REPLACE` into one of `tables`, or into a table named
/// only when it runs, as `line: statement`. A line that is a comment alone, `//` in Rust and `--`
/// in SQL, is skipped; a comment after code on its line is read as code, so a `//` in a string
/// hides nothing.
fn replaces(text: &str, sql: bool, tables: &[String]) -> Vec<String> {
    let comment = if sql { "--" } else { "//" };
    let code = text
        .replace("\\\n", " \n")
        .lines()
        .map(|l| {
            if l.trim_start().starts_with(comment) {
                ""
            } else {
                l
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let gap = r"(?:\s|\\[nrt]|/\*.*?\*/|--[^\n]*\n)+";
    let open = r#"(?:\\?["'`\[])?"#;
    let close = r#"(?:\\?["'`\]])?"#;
    let pattern = Regex::new(&format!(
        r"(?is)\b(?:INSERT{gap}OR{gap}REPLACE{gap}INTO|REPLACE{gap}INTO|UPDATE{gap}OR{gap}REPLACE){gap}(?:{open}\w+{close}\s*\.\s*)?{open}(\{{|\w+)"
    ))
    .expect("regex");
    pattern
        .captures_iter(&code)
        .filter(|c| &c[1] == "{" || tables.contains(&c[1].to_lowercase()))
        .map(|c| {
            let m = c.get(0).expect("whole match");
            let line = code[..m.start()].matches('\n').count() + 1;
            let statement = m.as_str().split_whitespace().collect::<Vec<_>>();
            format!("{line}: {}", statement.join(" "))
        })
        .collect()
}

#[test]
fn nothing_writes_a_synced_table_with_replace() {
    let tables = synced_tables();
    assert!(tables.len() > 20, "the registry syncs only {tables:?}");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found_files = Vec::new();
    files(&root, &mut found_files);
    let count = |dir: &str, extension: &str| {
        found_files
            .iter()
            .filter(|p| {
                p.strip_prefix(&root).is_ok_and(|r| r.starts_with(dir))
                    && p.extension().is_some_and(|e| e == extension)
            })
            .count()
    };
    assert!(count("crates", "rs") > 200, "too few sources");
    assert!(count("fuzz", "rs") > 0, "no fuzz targets");
    assert!(
        count("crates/engine/migrations", "sql") > 40,
        "too few migrations"
    );
    let mut found = Vec::new();
    for path in &found_files {
        let text = std::fs::read_to_string(path).expect("read source");
        let sql = path.extension().is_some_and(|e| e == "sql");
        let rel = path.strip_prefix(&root).unwrap_or(path);
        for at in replaces(&text, sql, &tables) {
            found.push(format!("{}:{at}", rel.display()));
        }
    }
    assert!(
        found.is_empty(),
        "REPLACE syncs as a removal and a creation; write a synced table with \
         INSERT … ON CONFLICT (its key) DO UPDATE:\n{}",
        found.join("\n")
    );
}

/// A table that settles a conflict by replacing turns a plain `INSERT` into a `REPLACE`.
#[tokio::test]
async fn no_synced_table_settles_a_conflict_by_replacing() {
    let storage = crate::Storage::open("sqlite::memory:").await.unwrap();
    let tables = synced_tables();
    let schema: Vec<(String, String)> =
        sqlx::query_as("SELECT name, sql FROM sqlite_master WHERE type = 'table' AND sql NOT NULL")
            .fetch_all(storage.pool())
            .await
            .unwrap();
    let laid: Vec<&str> = schema
        .iter()
        .filter(|(name, _)| tables.contains(&name.to_lowercase()))
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(laid.len(), tables.len(), "laid {laid:?} of {tables:?}");
    let replacing = Regex::new(r"(?i)\bON\s+CONFLICT\s+REPLACE\b").expect("regex");
    let found: Vec<&str> = schema
        .iter()
        .filter(|(name, sql)| tables.contains(&name.to_lowercase()) && replacing.is_match(sql))
        .map(|(name, _)| name.as_str())
        .collect();
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn the_scan_sees_each_form_and_only_synced_tables() {
    let tables = vec!["books".to_string(), "note_bodies".to_string()];
    let lines = |text: &str, sql: bool| -> Vec<String> {
        replaces(text, sql, &tables)
            .iter()
            .map(|r| r.split(':').next().unwrap().to_string())
            .collect()
    };
    let rust = [
        r#"let a = "INSERT OR REPLACE INTO books (id) VALUES (?)";"#,
        r#"let b = "replace into main.\"note_bodies\" VALUES (1)";"#,
        r#"let c = "INSERT OR \"#,
        r#"    REPLACE INTO Books VALUES (1)";"#,
        r#"let d = "UPDATE OR REPLACE books SET title = ?";"#,
        r#"let e = format!("REPLACE INTO {table} VALUES (1)");"#,
        r#"let f = "INSERT OR REPLACE INTO books_search VALUES (1)";"#,
        r#"    // INSERT OR REPLACE INTO books"#,
        r#"let g = "INSERT INTO books (id) VALUES (?) ON CONFLICT (id) DO UPDATE SET id = id";"#,
        r#"let h = "\"main\".\"books\""; let i = "REPLACE INTO \"main\".\"books\" VALUES (1)";"#,
        r#"let j = "REPLACE INTO 'books' VALUES (1)"; let k = "REPLACE INTO main . books";"#,
        r#"let l = "REPLACE /* why */ INTO books"; let m = "UPDATE /* x */ OR REPLACE books";"#,
        r#"let u = "https://example.test/"; let n = "INSERT OR REPLACE INTO books VALUES (1)";"#,
        r#"let o = "INSERT OR\nREPLACE INTO books VALUES (1)";"#,
    ]
    .join("\n");
    assert_eq!(
        lines(&rust, false),
        [
            "1", "2", "3", "5", "6", "10", "11", "11", "12", "12", "13", "14"
        ]
    );
    let sql = "-- REPLACE INTO books\nCREATE TRIGGER t AFTER INSERT ON x BEGIN\n  \
               REPLACE /* a\n  comment */ INTO note_bodies VALUES (1);\nEND;\n";
    assert_eq!(lines(sql, true), ["3"]);
}
