//! Printing and reading back: for every query the generator makes, `parse(print(q)) == q` and
//! printing is idempotent. The generator makes only canonical queries (what the parser itself
//! would produce): words that need no quotes, values in their field's normal form.

use proptest::prelude::*;
use rand_chacha::ChaCha8Rng;
use rand_core::{RngCore, SeedableRng};

use super::ast::{Cmp, DateExpr, DateUnit, Match, Node, NodeKind, Query, Scope, Term, Value};
use super::fields::{FIELDS, Shape};
use super::print::{is_bare_value, is_bare_word};
use super::{parse, print};

struct Gen {
    rng: ChaCha8Rng,
}

/// Characters that stress the lexer, the printer and SQL quoting alike.
const NASTY: &[&str] = &[
    "\"",
    "\\",
    "(",
    ")",
    ":",
    "-",
    "..",
    "*",
    "%",
    "_",
    "'",
    "OR",
    "NEAR",
    "AND",
    " ",
    "\t",
    "é",
    "ß",
    "Ω",
    "中文",
    "👍",
    "\u{301}",
    "Middlemarch",
    "Dorothea",
    "x",
    "1871",
];

impl Gen {
    fn below(&mut self, n: u32) -> u32 {
        self.rng.next_u32() % n
    }

    fn chance(&mut self, one_in: u32) -> bool {
        self.below(one_in) == 0
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u32) as usize]
    }

    fn nasty(&mut self, max: u32) -> String {
        let n = 1 + self.below(max);
        (0..n).map(|_| *self.pick(NASTY)).collect()
    }

    fn word(&mut self) -> String {
        loop {
            let w = self.nasty(4);
            let w = if self.chance(4) { format!("{w}*") } else { w };
            if is_bare_word(&w) {
                return w;
            }
        }
    }

    fn lower_word(&mut self) -> String {
        loop {
            let w = self.nasty(3).to_lowercase();
            if !w.trim().is_empty() && !w.contains(char::is_whitespace) && w == w.trim() {
                return w;
            }
        }
    }

    fn int(&mut self) -> i64 {
        match self.below(3) {
            0 => i64::from(self.below(3000)),
            1 => -i64::from(self.below(800)),
            _ => i64::from(self.rng.next_u32()),
        }
    }

    fn date(&mut self) -> DateExpr {
        let y = 1000 + self.below(9000) as i32;
        let m = 1 + self.below(12) as u8;
        match self.below(6) {
            0 => DateExpr::Year(y),
            1 => DateExpr::Month(y, m),
            2 => DateExpr::Day(y, m, 1 + self.below(28) as u8),
            3 => DateExpr::Today,
            4 => DateExpr::Yesterday,
            _ => DateExpr::Last(
                1 + self.below(400),
                *self.pick(&[
                    DateUnit::Days,
                    DateUnit::Weeks,
                    DateUnit::Months,
                    DateUnit::Years,
                ]),
            ),
        }
    }

    fn matched<T>(&mut self, one: impl Fn(&mut Gen) -> T) -> Match<T> {
        match self.below(4) {
            0 => Match::Is(one(self)),
            1 => {
                let a = (!self.chance(3)).then(|| one(self));
                let b = (!self.chance(3)).then(|| one(self));
                Match::Range(a, b)
            }
            _ => Match::Compare(*self.pick(&[Cmp::Lt, Cmp::Le, Cmp::Gt, Cmp::Ge]), one(self)),
        }
    }

    fn value(&mut self, shape: Shape, depth: u32) -> Value {
        match shape {
            Shape::Text | Shape::Ref => Value::Text(loop {
                let t = self.nasty(5);
                if !t.trim().is_empty() {
                    break t;
                }
            }),
            Shape::SubOrText(scope) => {
                if self.chance(2) {
                    Value::Query(Box::new(self.query(scope, depth + 1)))
                } else {
                    self.value(Shape::Text, depth)
                }
            }
            Shape::Sub(scope) => Value::Query(Box::new(self.query(scope, depth + 1))),
            Shape::Word(words) => Value::Text((*self.pick(words)).to_string()),
            Shape::FreeWord => Value::Text(self.lower_word()),
            Shape::Origin => Value::Text(self.lower_word().replace('_', "-")),
            Shape::Isbn => {
                Value::Text((*self.pick(&["9780141439549", "0141439548", "080442957X"])).into())
            }
            Shape::Doi => Value::Text((*self.pick(&["10.1000/182", "10.1038/nature12373"])).into()),
            Shape::Arxiv => Value::Text((*self.pick(&["2401.00001", "hep-th/9901001"])).into()),
            Shape::Zotero => Value::Text(
                (*self.pick(&["users/42/items/ABCD2345", "library/items/ZXCV0987"])).into(),
            ),
            Shape::Number => Value::Number(self.matched(Gen::int)),
            Shape::Date => Value::Date(self.matched(Gen::date)),
        }
    }

    fn query(&mut self, scope: Scope, depth: u32) -> Query {
        if depth > 0 && self.chance(5) {
            return Query::default();
        }
        Query {
            root: Some(self.node(scope, depth)),
        }
    }

    fn node(&mut self, scope: Scope, depth: u32) -> Node {
        let leaf = depth >= 3 || self.chance(2);
        let kind = if leaf {
            match self.below(4) {
                0 => NodeKind::Word(self.word()),
                1 => NodeKind::Phrase(if self.chance(6) {
                    String::new()
                } else {
                    self.nasty(6)
                }),
                _ => {
                    let fields: Vec<_> = FIELDS.iter().filter(|f| f.scope == scope).collect();
                    let f = *self.pick(&fields);
                    NodeKind::Term(Term {
                        field: f.name.to_string(),
                        value: self.value(f.shape, depth),
                        field_span: Default::default(),
                        value_span: Default::default(),
                    })
                }
            }
        } else {
            match self.below(3) {
                0 => NodeKind::Not(Box::new(self.node(scope, depth + 1))),
                n => {
                    let len = 2 + self.below(3);
                    let items = (0..len).map(|_| self.node(scope, depth + 1)).collect();
                    if n == 1 {
                        NodeKind::And(items)
                    } else {
                        NodeKind::Or(items)
                    }
                }
            }
        };
        Node::new(kind)
    }
}

fn generated(seed: [u8; 32]) -> (Scope, Query) {
    let mut g = Gen {
        rng: ChaCha8Rng::from_seed(seed),
    };
    let scope = *g.pick(&Scope::ALL);
    (scope, g.query(scope, 0))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(3000))]

    #[test]
    fn printing_then_parsing_gives_back_the_query(seed in any::<[u8; 32]>()) {
        let (scope, query) = generated(seed);
        let text = print(&query);
        let back = parse(scope, &text)
            .unwrap_or_else(|e| panic!("{text:?} does not read back in {scope}: {e} at {:?}", e.span));
        prop_assert_eq!(back.without_spans(), query.without_spans(), "{}", text);
        prop_assert_eq!(print(&back), text);
    }

    #[test]
    fn any_text_either_parses_to_a_fixed_point_or_is_refused(text in "\\PC{0,40}") {
        for scope in Scope::ALL {
            if let Ok(q) = parse(scope, &text) {
                let once = print(&q);
                let again = parse(scope, &once).expect("canonical text reads back");
                prop_assert_eq!(print(&again), once.clone());
                prop_assert_eq!(again.without_spans(), q.without_spans(), "{}", once);
            }
        }
    }
}

#[test]
fn the_generator_reaches_every_field_and_nesting() {
    let mut seen_fields = std::collections::HashSet::new();
    let mut deepest = 0;
    for i in 0u8..=255 {
        let (_, q) = generated([i; 32]);
        let text = print(&q);
        deepest = deepest.max(text.matches(":(").count());
        for f in FIELDS {
            if text.contains(&format!("{}:", f.name)) {
                seen_fields.insert(f.name);
            }
        }
    }
    assert!(deepest >= 2, "sub-queries nest");
    assert!(seen_fields.len() > 25, "{seen_fields:?}");
}

#[test]
fn canonical_text_is_tidy() {
    for (scope, text, canonical) in [
        (
            Scope::Items,
            "  Kind:Paper   tag:attention  ",
            "kind:paper tag:attention",
        ),
        (Scope::Items, "a (b c)", "a (b c)"),
        (Scope::Items, "(a b) OR (c)", "a b OR c"),
        (Scope::Items, "-(a OR b)", "-(a OR b)"),
        (Scope::Items, r#"title:"Middlemarch""#, "title:Middlemarch"),
        (
            Scope::Items,
            "year:1850..1880 year:>=1871",
            "year:1850..1880 year:>=1871",
        ),
        (
            Scope::Passages,
            "color:YELLOW book:(author:eliot)",
            "colour:yellow item:(author:eliot)",
        ),
        (Scope::Passages, "origin:apple_books", "origin:apple-books"),
        (Scope::Items, "isbn:978-0-14-143954-9", "isbn:9780141439549"),
        (Scope::Notes, "links-to:() 10:30", r#"links-to:() "10:30""#),
        (Scope::Notes, r#""say \"hi\"""#, r#""say \"hi\"""#),
    ] {
        assert_eq!(print(&parse(scope, text).unwrap()), canonical, "{text}");
    }
}

#[test]
fn bare_values_are_what_the_lexer_reads_whole() {
    assert!(is_bare_value("10.1000/x:y"));
    assert!(is_bare_value("-x"));
    assert!(!is_bare_value("a b"));
    assert!(!is_bare_value("(x"));
}
