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

/// A PDF of `objects`, numbered as given.
fn table_pdf(objects: &[(usize, Vec<u8>)]) -> Vec<u8> {
    let mut out = b"%PDF-1.5\n".to_vec();
    let mut at = std::collections::BTreeMap::new();
    for (n, body) in objects {
        at.insert(*n, out.len());
        out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let size = at.keys().max().map_or(1, |m| m + 1);
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for n in 1..size {
        match at.get(&n) {
            Some(o) => out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes()),
            None => out.extend_from_slice(b"0000000000 65535 f \n"),
        }
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    out
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut s = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    s.extend_from_slice(data);
    s.extend_from_slice(b"\nendstream");
    s
}

/// A page whose contents list, `refs` times, a stream that takes `kb` KiB of empty deflate
/// blocks to inflate to nothing: slow, in little memory.
fn slow_contents(kb: usize, refs: usize) -> Vec<u8> {
    let mut z = vec![0x78, 0x01];
    for _ in 0..(kb * 1024 / 5).max(1) {
        z.extend_from_slice(&[0, 0, 0, 0xff, 0xff]);
    }
    z.extend_from_slice(&[1, 0, 0, 0xff, 0xff, 0, 0, 0, 1]);
    let contents = format!("[{}]", "6 0 R ".repeat(refs));
    table_pdf(&[
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {contents} >>")
                .into_bytes(),
        ),
        (6, stream("/Filter /FlateDecode", &z)),
    ])
}

#[test]
fn a_file_identified_is_answered_while_an_import_is_held_up_by_a_slow_one() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let root = tempfile::tempdir().unwrap();
    let slow = root.path().join("Slow.pdf");
    std::fs::write(&slow, slow_contents(64, 100_000)).unwrap();
    let plain = root.path().join("Middlemarch.pdf");
    std::fs::write(
        &plain,
        bookmole::pdf::synthetic_pdf(3, Some(b"Middlemarch")),
    )
    .unwrap();
    let socket = root.path().join("d.sock");
    let mut daemon = sandbox::command(root.path())
        .args(["--no-auto-sync", "--socket"])
        .arg(&socket)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let up = Instant::now();
    while UnixStream::connect(&socket).is_err() {
        assert!(up.elapsed() < Duration::from_secs(60), "no socket");
        std::thread::sleep(Duration::from_millis(50));
    }
    let ask = |method: &str, path: &std::path::Path| {
        let mut params = serde_json::json!({ "path": path });
        if method == "import_file" {
            params["new"] = true.into();
        }
        let line =
            serde_json::json!({ "id": 1, "request": { "method": method, "params": params } });
        let socket = socket.clone();
        std::thread::spawn(move || {
            let mut stream = UnixStream::connect(&socket).unwrap();
            writeln!(stream, "{line}").unwrap();
            let mut answer = String::new();
            BufReader::new(stream).read_line(&mut answer).unwrap();
            answer
        })
    };
    let import = ask("import_file", &slow);
    std::thread::sleep(Duration::from_secs(1));
    let asked = Instant::now();
    let answer = ask("identify_file", &plain).join().unwrap();
    let took = asked.elapsed();
    let still_importing = !import.is_finished();
    let _ = daemon.kill();
    let _ = daemon.wait();
    assert!(answer.contains(r#""status":"ok""#), "{answer}");
    assert!(answer.contains("Middlemarch"), "{answer}");
    assert!(took < Duration::from_secs(10), "{took:?}");
    assert!(still_importing, "the import read the slow file in {took:?}");
}
