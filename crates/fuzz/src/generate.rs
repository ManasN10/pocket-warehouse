//! Random queries over the tables of [`crate::tables`].

use std::fmt::Write;

use rand::Rng;
use rand::seq::IndexedRandom;

use crate::compare::Order;

/// A query kept in parts, so that the shrinker can drop them one at a time.
#[derive(Debug, Clone, PartialEq)]
pub struct RandomQuery {
    /// Aliases with the table each stands for.
    pub from: Vec<(String, String)>,
    /// Conditions joined with `AND`.
    pub filters: Vec<String>,
    pub select: Vec<String>,
    /// `None` for a query that does not group.
    pub group: Option<Vec<String>>,
    pub having: Vec<String>,
    /// Output column, and what follows it in `ORDER BY`.
    pub order: Vec<(usize, &'static str)>,
    pub limit: Option<(usize, usize)>,
    /// Write joins as `JOIN ... ON` where possible.
    pub explicit_join: bool,
}

impl RandomQuery {
    pub fn sql(&self) -> String {
        let mut sql = format!("SELECT {} FROM ", self.select.join(", "));
        let mut filters: Vec<&String> = self.filters.iter().collect();
        for (i, (alias, table)) in self.from.iter().enumerate() {
            if i == 0 {
                let _ = write!(sql, "{table} AS {alias}");
            } else if self.explicit_join && i < self.from.len() && !filters.is_empty() {
                // A condition may name only tables that came before it.
                let later: Vec<String> = self.from[i + 1..]
                    .iter()
                    .map(|(a, _)| format!("{a}."))
                    .collect();
                let usable = filters.iter().position(|f| {
                    f.contains(&format!("{alias}.")) && !later.iter().any(|l| f.contains(l))
                });
                match usable {
                    Some(at) => {
                        let on = filters.remove(at);
                        let _ = write!(sql, " JOIN {table} AS {alias} ON {on}");
                    }
                    None => {
                        let _ = write!(sql, " CROSS JOIN {table} AS {alias}");
                    }
                }
            } else {
                let _ = write!(sql, ", {table} AS {alias}");
            }
        }
        let and = |parts: &[&String]| {
            parts
                .iter()
                .map(|p| p.as_str())
                .collect::<Vec<_>>()
                .join(" AND ")
        };
        if !filters.is_empty() {
            let _ = write!(sql, " WHERE {}", and(&filters));
        }
        if let Some(group) = self.group.as_ref().filter(|g| !g.is_empty()) {
            let _ = write!(sql, " GROUP BY {}", group.join(", "));
        }
        if !self.having.is_empty() {
            let _ = write!(
                sql,
                " HAVING {}",
                and(&self.having.iter().collect::<Vec<_>>())
            );
        }
        if !self.order.is_empty() {
            let keys: Vec<String> = self
                .order
                .iter()
                .map(|(c, how)| format!("{}{how}", c + 1))
                .collect();
            let _ = write!(sql, " ORDER BY {}", keys.join(", "));
        }
        if let Some((limit, offset)) = self.limit {
            let _ = write!(sql, " LIMIT {limit}");
            if offset > 0 {
                let _ = write!(sql, " OFFSET {offset}");
            }
        }
        sql
    }

    pub fn order(&self) -> Order {
        Order {
            keys: self.order.iter().map(|(c, _)| *c).collect(),
            limited: self.limit.is_some(),
            skipped: self.limit.is_some_and(|(_, offset)| offset > 0),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Integer,
    Decimal,
    Float,
    Text,
    Date,
    Boolean,
}

const KINDS: [Kind; 6] = [
    Kind::Integer,
    Kind::Decimal,
    Kind::Float,
    Kind::Text,
    Kind::Date,
    Kind::Boolean,
];

struct Generator<'a, R: Rng> {
    rng: &'a mut R,
    aliases: Vec<String>,
}

impl<R: Rng> Generator<'_, R> {
    fn pick<'t>(&mut self, options: &[&'t str]) -> &'t str {
        options.choose(self.rng).copied().unwrap_or_default()
    }

    fn column(&mut self, kind: Kind) -> String {
        let alias = self.aliases.choose(self.rng).cloned().unwrap_or_default();
        let name = match kind {
            Kind::Integer => self.pick(&["k", "b"]),
            Kind::Decimal => self.pick(&["d", "e"]),
            Kind::Float => "f",
            Kind::Text => "s",
            Kind::Date => "t",
            Kind::Boolean => "o",
        };
        format!("{alias}.{name}")
    }

    fn constant(&mut self, kind: Kind) -> String {
        match kind {
            Kind::Integer if self.rng.random_bool(0.7) => self.rng.random_range(-4..5).to_string(),
            Kind::Integer => self.rng.random_range(-60..60).to_string(),
            // The tables hold multiples of 0.37 and 0.0037.
            Kind::Decimal if self.rng.random_bool(0.6) => {
                let v = 37 * self.rng.random_range(0..5);
                format!("{}.{:02}", v / 100, v % 100)
            }
            Kind::Decimal => {
                let v: i32 = self.rng.random_range(0..4000);
                format!("{}.{:02}", v / 100, v % 100)
            }
            Kind::Float => format!("{}e0", f64::from(self.rng.random_range(-6..10)) * 0.25),
            Kind::Text => {
                let word = self.pick(&["", "a", "ab", "abc", "Abc", "w12", "zebra", "é"]);
                format!("'{word}'")
            }
            Kind::Date => {
                let day = self.rng.random_range(1..=28);
                format!("DATE '1994-{:02}-{day:02}'", self.rng.random_range(7..=9))
            }
            Kind::Boolean => self.pick(&["true", "false"]).into(),
        }
    }

    fn value(&mut self, kind: Kind, depth: usize) -> String {
        if depth == 0 || self.rng.random_bool(0.4) {
            return match self.rng.random_range(0..20) {
                0..=3 => self.constant(kind),
                4 => "NULL".into(),
                _ => self.column(kind),
            };
        }
        if self.rng.random_bool(0.2) {
            let when = self.condition(depth - 1);
            let (a, b) = (self.value(kind, depth - 1), self.value(kind, depth - 1));
            // Two bare nulls would leave the result without a type.
            let b = if a == "NULL" && b == "NULL" {
                self.column(kind)
            } else {
                b
            };
            return if self.rng.random_bool(0.2) && a != "NULL" {
                format!("CASE WHEN {when} THEN {a} END")
            } else {
                format!("CASE WHEN {when} THEN {a} ELSE {b} END")
            };
        }
        match kind {
            Kind::Integer | Kind::Decimal | Kind::Float => {
                let op = self.pick(&["+", "-", "*"]);
                let other = if self.rng.random_bool(0.3) {
                    Kind::Integer
                } else {
                    kind
                };
                let (a, b) = (self.column(kind), self.value(other, depth - 1));
                match self.rng.random_range(0..10) {
                    0 => format!("(-{a})"),
                    1 if kind == Kind::Float => format!("({a} / {b})"),
                    _ => format!("({a} {op} {b})"),
                }
            }
            Kind::Boolean => format!("({})", self.condition(depth - 1)),
            Kind::Text | Kind::Date => self.column(kind),
        }
    }

    fn condition(&mut self, depth: usize) -> String {
        if depth > 0 && self.rng.random_bool(0.35) {
            let (a, b) = (self.condition(depth - 1), self.condition(depth - 1));
            return match self.rng.random_range(0..5) {
                0 | 1 => format!("({a} AND {b})"),
                2 | 3 => format!("({a} OR {b})"),
                _ => format!("NOT ({a})"),
            };
        }
        let kind = *KINDS.choose(self.rng).unwrap_or(&Kind::Integer);
        let left = self.column(kind);
        let not = if self.rng.random_bool(0.25) {
            "NOT "
        } else {
            ""
        };
        match self.rng.random_range(0..12) {
            0 => format!("{left} IS {not}NULL"),
            1 => {
                let mut items: Vec<String> = (0..self.rng.random_range(1..4))
                    .map(|_| self.constant(kind))
                    .collect();
                if self.rng.random_bool(0.15) {
                    items.push("NULL".into());
                }
                format!("{left} {not}IN ({})", items.join(", "))
            }
            2 => {
                let (low, high) = (self.constant(kind), self.constant(kind));
                format!("{left} {not}BETWEEN {low} AND {high}")
            }
            3 | 4 if kind == Kind::Text => {
                let pattern = self.pick(&["a%", "%c", "%b%", "_b%", "%", "", "a_c", "%e%r%", "w_"]);
                format!("{left} {not}LIKE '{pattern}'")
            }
            3 | 4 if kind == Kind::Date => {
                let op = self.pick(&["<", ">=", "="]);
                let sign = self.pick(&["+", "-"]);
                let unit = self.pick(&["DAY", "MONTH", "YEAR"]);
                let (other, n) = (self.column(kind), self.rng.random_range(0..5));
                format!("{left} {op} {other} {sign} INTERVAL '{n}' {unit}")
            }
            5 if kind == Kind::Boolean => left,
            _ => {
                let op = self.pick(&["=", "<>", "<", "<=", ">", ">="]);
                let right = self.value(kind, depth.min(1));
                format!("{left} {op} {right}")
            }
        }
    }

    fn aggregate(&mut self) -> String {
        let kind = *KINDS.choose(self.rng).unwrap_or(&Kind::Integer);
        let numeric = *[Kind::Integer, Kind::Decimal, Kind::Float]
            .choose(self.rng)
            .unwrap_or(&Kind::Integer);
        match self.rng.random_range(0..7) {
            0 => "count(*)".into(),
            1 => format!("count({})", self.column(kind)),
            2 | 3 => format!("sum({})", self.input(numeric)),
            4 => format!("avg({})", self.input(numeric)),
            5 => format!("min({})", self.input(kind)),
            _ => format!("max({})", self.input(kind)),
        }
    }

    /// An aggregate input that always has a type.
    fn input(&mut self, kind: Kind) -> String {
        match self.value(kind, 1) {
            v if v == "NULL" => self.column(kind),
            v => v,
        }
    }
}

/// Most rows a join can return before a query is made to use fewer tables.
/// Skewed keys can match nearly every pair, so this is not a rare case.
const MAX_PAIRS: usize = 300_000;

/// `tables` holds names and row counts.
pub fn random_query(tables: &[(String, usize)], rng: &mut impl Rng) -> RandomQuery {
    let count = *[1, 1, 1, 2, 2, 3].choose(rng).unwrap_or(&1);
    let mut from: Vec<(String, String)> = Vec::new();
    let mut pairs = 1;
    for i in 0..count {
        let (table, rows) = tables.choose(rng).cloned().unwrap_or_default();
        pairs *= rows.max(1);
        if i == 0 || pairs <= MAX_PAIRS {
            from.push((format!("x{}", from.len()), table));
        } else {
            break;
        }
    }
    let count = from.len();
    let mut g = Generator {
        aliases: from.iter().map(|(a, _)| a.clone()).collect(),
        rng,
    };
    let mut filters = Vec::new();
    for i in 1..count {
        let other = format!("x{}", g.rng.random_range(0..i));
        let key = g.pick(&["k", "k", "k", "b", "d", "s", "t", "f"]);
        filters.push(format!("x{i}.{key} = {other}.{key}"));
        if g.rng.random_bool(0.15) {
            filters.push(format!("x{i}.k = {other}.b"));
        }
    }
    for _ in 0..g.rng.random_range(0..3) {
        filters.push(g.condition(2));
    }

    let grouped = g.rng.random_bool(0.55);
    let (mut select, mut group, mut having) = (Vec::new(), None, Vec::new());
    if grouped {
        let mut keys: Vec<String> = Vec::new();
        for _ in 0..*[0, 1, 1, 2, 3].choose(g.rng).unwrap_or(&1) {
            let kind = *KINDS.choose(g.rng).unwrap_or(&Kind::Integer);
            let key = match kind {
                Kind::Integer if g.rng.random_bool(0.2) => format!("{} + 1", g.column(kind)),
                _ => g.column(kind),
            };
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        select.extend(keys.iter().cloned());
        for _ in 0..g.rng.random_range(1..4) {
            select.push(g.aggregate());
        }
        if g.rng.random_bool(0.2) {
            having.push(format!("count(*) > {}", g.rng.random_range(0..4)));
        }
        group = Some(keys);
    } else {
        for _ in 0..g.rng.random_range(1..5) {
            let kind = *KINDS.choose(g.rng).unwrap_or(&Kind::Integer);
            select.push(g.input(kind));
        }
    }

    let mut order: Vec<(usize, &'static str)> = Vec::new();
    if g.rng.random_bool(0.5) {
        for _ in 0..g.rng.random_range(1..=select.len()) {
            let column = g.rng.random_range(0..select.len());
            if order.iter().all(|(c, _)| *c != column) {
                let how = g.pick(&["", " DESC", " NULLS FIRST", " DESC NULLS FIRST", " ASC"]);
                order.push((column, how));
            }
        }
    }
    let limit = (!order.is_empty() && g.rng.random_bool(0.5)).then(|| {
        (
            g.rng.random_range(0..30),
            *[0, 0, 3].choose(g.rng).unwrap_or(&0),
        )
    });
    RandomQuery {
        from,
        filters,
        select,
        group,
        having,
        order,
        limit,
        explicit_join: g.rng.random_bool(0.5),
    }
}
