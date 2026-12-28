//! Fuzz `links::scan`, which reads the links in a note's body, over arbitrary UTF-8: it must not
//! panic, and every span it returns must be a run of the body's own bytes, in order.

#![no_main]

use bookmole::links::scan;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|body: &str| {
    let found = scan(body);
    let mut last = 0;
    for link in &found.links {
        let span = link.span.clone();
        assert!(span.start < span.end && span.end <= body.len(), "{span:?}");
        assert!(body.is_char_boundary(span.start) && body.is_char_boundary(span.end));
        assert!(span.start >= last, "links overlap or go back: {:?}", found.links);
        last = span.end;
        if let Some(title) = &link.title {
            assert!(!title.is_empty() && body[span].contains(title.as_str()));
        }
    }
    for block in &found.blocks {
        assert_eq!(body[block.span.clone()], format!("^{}", block.id));
    }
});
