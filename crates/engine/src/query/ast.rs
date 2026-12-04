//! The parsed form of a query. A node's `span` is where it came from in the text, in bytes; a
//! query built by hand has empty spans, and equality of two queries is equality of their
//! [`Query::without_spans`].

use std::fmt;

/// What a query finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    Items,
    Passages,
    Notes,
}

impl Scope {
    pub const ALL: [Scope; 3] = [Scope::Items, Scope::Passages, Scope::Notes];

    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Items => "items",
            Scope::Passages => "passages",
            Scope::Notes => "notes",
        }
    }

    pub fn parse(word: &str) -> Option<Scope> {
        Scope::ALL.into_iter().find(|s| s.as_str() == word)
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Byte offsets `[start, end)` into the query text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Span {
        Span { start, end }
    }

    pub(crate) fn to(self, other: Span) -> Span {
        Span::new(self.start, other.end)
    }
}

/// A whole query, or a sub-query inside parentheses. `root: None` matches everything in scope.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    pub root: Option<Node>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub kind: NodeKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NodeKind {
    /// Two or more nodes that must all match: written side by side.
    And(Vec<Node>),
    /// Two or more nodes of which one must match: written with `OR` between them.
    Or(Vec<Node>),
    /// Written with a leading `-`.
    Not(Box<Node>),
    /// Free text: one word, matched in the scope's own text. A trailing `*` matches the start of
    /// a word.
    Word(String),
    /// Free text in double quotes: these words, in this order.
    Phrase(String),
    Term(Term),
}

/// `field:value`.
#[derive(Debug, Clone, PartialEq)]
pub struct Term {
    /// The field's canonical name: an alias is replaced when parsed.
    pub field: String,
    pub value: Value,
    pub field_span: Span,
    pub value_span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// A word or a quoted phrase, already in the form its field keeps (lower case for a word
    /// from a vocabulary, a normalised ISBN, DOI or arXiv id).
    Text(String),
    Number(Match<i64>),
    Date(Match<DateExpr>),
    /// A sub-query in parentheses, in the scope the field names.
    Query(Box<Query>),
}

/// How a number or date field is compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match<T> {
    Is(T),
    /// Inclusive at both ends; an absent end is open. `..` alone means the field has a value.
    Range(Option<T>, Option<T>),
    Compare(Cmp, T),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
}

impl Cmp {
    pub fn as_str(self) -> &'static str {
        match self {
            Cmp::Lt => "<",
            Cmp::Le => "<=",
            Cmp::Gt => ">",
            Cmp::Ge => ">=",
        }
    }
}

/// A span of days. Calendar dates are in the reader's zone; relative ones count back from the
/// reader's today, which the caller supplies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateExpr {
    Year(i32),
    Month(i32, u8),
    Day(i32, u8, u8),
    Today,
    Yesterday,
    /// The last `n` units, ending with today: `7d` is today and the six days before it.
    Last(u32, DateUnit),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateUnit {
    Days,
    Weeks,
    Months,
    Years,
}

impl DateUnit {
    pub fn letter(self) -> char {
        match self {
            DateUnit::Days => 'd',
            DateUnit::Weeks => 'w',
            DateUnit::Months => 'm',
            DateUnit::Years => 'y',
        }
    }
}

impl Query {
    /// The same query with every span emptied, for comparing two queries by meaning.
    pub fn without_spans(&self) -> Query {
        Query {
            root: self.root.as_ref().map(Node::without_spans),
        }
    }

    /// Whether any node of this query, outside its sub-queries, satisfies `pred`.
    pub(crate) fn any_node(&self, pred: &impl Fn(&Node) -> bool) -> bool {
        self.root.as_ref().is_some_and(|n| n.any(pred))
    }
}

impl Node {
    pub fn new(kind: NodeKind) -> Node {
        Node {
            kind,
            span: Span::default(),
        }
    }

    fn without_spans(&self) -> Node {
        let kind = match &self.kind {
            NodeKind::And(items) => NodeKind::And(items.iter().map(Node::without_spans).collect()),
            NodeKind::Or(items) => NodeKind::Or(items.iter().map(Node::without_spans).collect()),
            NodeKind::Not(inner) => NodeKind::Not(Box::new(inner.without_spans())),
            NodeKind::Word(w) => NodeKind::Word(w.clone()),
            NodeKind::Phrase(p) => NodeKind::Phrase(p.clone()),
            NodeKind::Term(t) => NodeKind::Term(Term {
                field: t.field.clone(),
                value: match &t.value {
                    Value::Query(q) => Value::Query(Box::new(q.without_spans())),
                    other => other.clone(),
                },
                field_span: Span::default(),
                value_span: Span::default(),
            }),
        };
        Node::new(kind)
    }

    fn any(&self, pred: &impl Fn(&Node) -> bool) -> bool {
        if pred(self) {
            return true;
        }
        match &self.kind {
            NodeKind::And(items) | NodeKind::Or(items) => items.iter().any(|n| n.any(pred)),
            NodeKind::Not(inner) => inner.any(pred),
            _ => false,
        }
    }
}
