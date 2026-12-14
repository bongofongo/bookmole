//! The program answers as its own PDF helper: its `main` asks first thing.

mod sandbox;

use bookmole::pdf_helper::{Limits, Operation, Route, TestHelper};

#[test]
fn the_program_reads_pdfs_as_its_own_helper() {
    let root = tempfile::tempdir().unwrap();
    let started = root.path().to_path_buf();
    let helper = TestHelper::new(move || sandbox::command(&started), Limits::default());
    let p = root.path().join("middlemarch.pdf");
    std::fs::write(&p, bookmole::pdf::synthetic_pdf(3, Some(b"Middlemarch"))).unwrap();
    let (read, route) = helper.evidence(&p, &Operation::batch());
    assert_eq!(route, Route::Helper);
    assert_eq!(read.unwrap().titles, ["Middlemarch"]);
}
