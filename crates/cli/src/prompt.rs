use std::io::{self, Write};

use anyhow::Result;

pub fn get_user_input(prompt: &str) -> Result<String> {
    Ok(ask(prompt)?.unwrap_or_default())
}

/// [`get_user_input`], with `None` once input has ended, for a caller that would ask again.
pub fn ask(prompt: &str) -> Result<Option<String>> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut input = String::new();
    let read = io::stdin().read_line(&mut input)?;
    Ok((read > 0).then(|| input.trim().to_string()))
}

pub fn confirm(prompt: &str) -> Result<bool> {
    Ok(matches!(
        get_user_input(&format!("{prompt} [y/N]: "))?
            .to_lowercase()
            .as_str(),
        "y" | "yes"
    ))
}

/// Prompt for an index below `len`; empty input returns None.
pub fn select_element(prompt: &str, len: usize) -> Result<Option<usize>> {
    loop {
        let raw = get_user_input(prompt)?;
        if raw.is_empty() {
            return Ok(None);
        }
        match raw.parse::<usize>() {
            Ok(i) if i < len => return Ok(Some(i)),
            Ok(_) => println!("out of bounds, try again."),
            Err(e) => println!("{e}, try again."),
        }
    }
}

/// Compose text in $EDITOR (fallback vi) via a temp file.
pub fn edit_in_editor(initial: &str) -> Result<String> {
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".to_string());
    let path = tempfile::Builder::new()
        .prefix("bookmole-note-")
        .suffix(".md")
        .tempfile()?
        .into_temp_path();
    std::fs::write(&path, initial)?;
    let status = std::process::Command::new(&editor).arg(&path).status()?;
    if !status.success() {
        let kept = path.keep()?;
        anyhow::bail!(
            "{editor} exited with {status}; the draft is kept at {}",
            kept.display()
        );
    }
    let text = std::fs::read_to_string(&path)?;
    Ok(text.trim().to_string())
}

/// Edits a note's body in $EDITOR and saves it from the body the editor was given. When a sync
/// changed the note meanwhile, nothing is written: the editor opens again with both versions
/// between marker lines, and the reader keeps what they want. Leaving a marker line in saves
/// nothing and keeps the draft in a file.
pub async fn edit_note(
    engine: &bookmole::Engine,
    note: &bookmole::NoteRecord,
    what: &str,
) -> Result<()> {
    let given = engine.note_body_based(note).await?;
    let (mut base, mut shown) = (given.base, given.body.clone());
    let mut buffer = given.body;
    loop {
        let edited = edit_in_editor(&buffer)?;
        if bookmole::holds_version_markers(&edited) {
            let kept = tempfile::Builder::new()
                .prefix("bookmole-note-")
                .suffix(".md")
                .tempfile()?
                .into_temp_path()
                .keep()?;
            std::fs::write(&kept, &edited)?;
            anyhow::bail!(
                "not saved: the marker lines are still in; your draft is kept at {}",
                kept.display()
            );
        }
        if edited.trim() == shown.trim() {
            return Ok(());
        }
        match engine.update_note_body_from(note, &base, &edited).await {
            Ok(_) => return Ok(()),
            Err(bookmole::EngineError::ChangedSinceRead { now, .. }) => {
                let bookmole::StoredNow::NoteBody(now) = *now else {
                    anyhow::bail!("not saved: the {what} changed meanwhile");
                };
                eprintln!(
                    "this {what} changed on another device while it was open, so nothing was saved; \
                     both versions are in the editor: keep what you want and remove the marker lines"
                );
                buffer = bookmole::both_versions(&edited, &now.body);
                base = now.base;
                shown = now.body;
            }
            Err(e) => return Err(e.into()),
        }
    }
}
