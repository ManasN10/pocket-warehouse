//! Resolves names and types, and builds the first logical plan.
//!
//! Every expression is bound against the columns of all tables in `FROM`, laid
//! side by side in the order they are written. Join order is chosen after that,
//! and the expressions are then pointed at their final positions.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use pw_catalog::{Catalog, Table};
use pw_expr::{BinaryOp, DataType, Expr, LikePattern, Scalar, common_type};
use sqlparser::ast::{
    self, BinaryOperator, DateTimeField, FunctionArg, FunctionArgExpr, FunctionArguments,
    GroupByExpr, InTarget, JoinConstraint, JoinOperator, LimitClause, OrderByKind, OrderBySort,
    Query, Select, SelectItem, SelectItemQualifiedWildcardKind, SetExpr, TableFactor,
    UnaryOperator, Value,
};

use crate::error::{position, unsupported};
use crate::plan::{Aggregate, AggregateFunction, BuildSide, Join, LogicalPlan, Scan, SortKey};
use crate::{Error, Result};

/// Builds a plan for `query`, with no optimization beyond choosing join keys.
pub fn bind(query: &Query, catalog: &Catalog) -> Result<LogicalPlan> {
    reject_query_clauses(query)?;
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(unsupported("this kind of query", query.body.as_ref()));
    };
    reject_select_clauses(select)?;

    let (scope, on_conditions) = Scope::from_tables(select, catalog)?;
    let mut binder = Binder {
        scope: &scope,
        aliases: vec![],
        aliases_first: false,
        aggregates: None,
        resolving: vec![],
    };

    let mut conditions = Vec::new();
    for condition in on_conditions.into_iter().chain(&select.selection) {
        let bound = binder.expr(condition)?.cast(&DataType::Boolean)?;
        conditions.extend(bound.split_conjunction());
    }
    let (mut plan, layout) = join_tables(&scope, conditions);

    // SELECT list. Aggregates found on the way are collected by the binder.
    binder.aggregates = Some(vec![]);
    let mut outputs: Vec<(Expr, String)> = Vec::new();
    for item in &select.projection {
        binder.select_item(item, &mut outputs)?;
    }
    binder.aliases = select
        .projection
        .iter()
        .filter_map(|item| match item {
            SelectItem::ExprWithAlias { expr, alias } => Some((alias.value.clone(), expr)),
            _ => None,
        })
        .collect();

    let groups = binder.group_by(&select.group_by, &outputs)?;
    let mut having = match &select.having {
        Some(h) => Some(binder.expr(h)?.cast(&DataType::Boolean)?),
        None => None,
    };
    let (mut order, visible) = (Vec::new(), outputs.len());
    binder.aliases_first = true;
    if let Some(order_by) = &query.order_by {
        let OrderByKind::Expressions(keys) = &order_by.kind else {
            return Err(unsupported("ORDER BY ALL", query));
        };
        for key in keys {
            order.push(binder.order_key(key, &mut outputs, visible)?);
        }
    }

    let aggregates = binder.aggregates.take().unwrap_or_default();
    let width = scope.width;
    let place = |c: usize| if c < width { layout[c] } else { c };
    if !groups.is_empty() || !aggregates.is_empty() || having.is_some() {
        let after = |e: Expr| after_grouping(e, &groups, width);
        for (e, _) in &mut outputs {
            *e = after(e.clone())?;
        }
        having = having.map(after).transpose()?;
        plan = LogicalPlan::Aggregate {
            input: Box::new(plan),
            groups: groups.iter().map(|g| g.clone().remap(&place)).collect(),
            aggregates: aggregates
                .into_iter()
                .map(|a| Aggregate {
                    input: a.input.map(|e| e.remap(&place)),
                    ..a
                })
                .collect(),
        };
        if let Some(predicate) = having {
            plan = LogicalPlan::Filter {
                input: Box::new(plan),
                predicate,
            };
        }
    } else {
        for (e, _) in &mut outputs {
            *e = e.clone().remap(&place);
        }
    }

    let names: Vec<(DataType, String)> = outputs
        .iter()
        .map(|(e, n)| (e.data_type(), n.clone()))
        .collect();
    plan = LogicalPlan::Project {
        input: Box::new(plan),
        exprs: outputs,
    };
    let (offset, fetch) = limit(query)?;
    if !order.is_empty() {
        let keys = order
            .into_iter()
            .map(|o| SortKey {
                expr: Expr::column(
                    o.output,
                    names[o.output].1.clone(),
                    names[o.output].0.clone(),
                ),
                descending: o.descending,
                nulls_first: o.nulls_first,
            })
            .collect();
        plan = LogicalPlan::Sort {
            input: Box::new(plan),
            keys,
            fetch: fetch.map(|n| n.saturating_add(offset)),
        };
    }
    if fetch.is_some() || offset > 0 {
        plan = LogicalPlan::Limit {
            input: Box::new(plan),
            offset,
            fetch,
        };
    }
    if names.len() > visible {
        // Drop the columns that were only there to sort by.
        let exprs = names[..visible]
            .iter()
            .enumerate()
            .map(|(i, (ty, n))| (Expr::column(i, n.clone(), ty.clone()), n.clone()))
            .collect();
        plan = LogicalPlan::Project {
            input: Box::new(plan),
            exprs,
        };
    }
    Ok(plan)
}

fn reject_query_clauses(q: &Query) -> Result<()> {
    let clause = if q.with.is_some() {
        "WITH"
    } else if q.fetch.is_some() {
        "FETCH"
    } else if !q.locks.is_empty() {
        "FOR UPDATE"
    } else if !q.pipe_operators.is_empty() {
        "pipe syntax"
    } else if q.for_clause.is_some() || q.settings.is_some() || q.format_clause.is_some() {
        "a FOR, SETTINGS or FORMAT clause"
    } else {
        return Ok(());
    };
    Err(unsupported(clause, q))
}

fn reject_select_clauses(s: &Select) -> Result<()> {
    let clause = if s.distinct.is_some() {
        "SELECT DISTINCT"
    } else if s.from.is_empty() {
        "a query without FROM"
    } else if s.qualify.is_some() || !s.named_window.is_empty() {
        "a window clause"
    } else if s.top.is_some() || s.into.is_some() || s.exclude.is_some() {
        "a TOP, INTO or EXCLUDE clause"
    } else if !s.lateral_views.is_empty()
        || s.prewhere.is_some()
        || !s.connect_by.is_empty()
        || !s.cluster_by.is_empty()
        || !s.distribute_by.is_empty()
        || !s.sort_by.is_empty()
        || s.value_table_mode.is_some()
        || s.select_modifiers.is_some()
    {
        "this clause"
    } else {
        return Ok(());
    };
    Err(unsupported(clause, s))
}

fn limit(query: &Query) -> Result<(usize, Option<usize>)> {
    let count = |e: &ast::Expr| -> Result<usize> {
        if let ast::Expr::Value(v) = e
            && let Value::Number(text, _) = &v.value
            && let Ok(n) = text.parse()
        {
            return Ok(n);
        }
        Err(unsupported("LIMIT or OFFSET that is not a whole number", e))
    };
    match &query.limit_clause {
        None => Ok((0, None)),
        Some(LimitClause::LimitOffset {
            limit,
            offset,
            limit_by,
        }) if limit_by.is_empty() => Ok((
            offset.as_ref().map_or(Ok(0), |o| count(&o.value))?,
            limit.as_ref().map(count).transpose()?,
        )),
        Some(_) => Err(unsupported("this LIMIT clause", query)),
    }
}

/// One table in `FROM`.
struct Source {
    table: Arc<Table>,
    alias: String,
    /// Position of its first column among the columns of all tables.
    offset: usize,
}

struct Scope {
    sources: Vec<Source>,
    width: usize,
}

impl Scope {
    /// Finds the tables of `FROM`, and the conditions of its joins.
    fn from_tables<'a>(
        select: &'a Select,
        catalog: &Catalog,
    ) -> Result<(Scope, Vec<&'a ast::Expr>)> {
        let mut scope = Scope {
            sources: vec![],
            width: 0,
        };
        let mut conditions = Vec::new();
        for from in &select.from {
            scope.add(&from.relation, catalog)?;
            for join in &from.joins {
                scope.add(&join.relation, catalog)?;
                match &join.join_operator {
                    JoinOperator::Join(JoinConstraint::On(e))
                    | JoinOperator::Inner(JoinConstraint::On(e)) => conditions.push(e),
                    JoinOperator::CrossJoin(JoinConstraint::None) => {}
                    _ => {
                        return Err(unsupported(
                            "this join (only INNER JOIN ... ON and CROSS JOIN)",
                            join,
                        ));
                    }
                }
            }
        }
        Ok((scope, conditions))
    }

    fn add(&mut self, factor: &TableFactor, catalog: &Catalog) -> Result<()> {
        let TableFactor::Table {
            name,
            alias,
            args: None,
            ..
        } = factor
        else {
            return Err(unsupported("this in FROM (only tables and files)", factor));
        };
        let ident = match name.0.as_slice() {
            [part] => part.as_ident(),
            _ => None,
        }
        .ok_or_else(|| unsupported("a table name with several parts", factor))?;
        let text = &ident.value;
        let table = match catalog.get(text) {
            Some(table) => table,
            // DuckDB style: a quoted name that ends in .parquet is a file.
            None if ident.quote_style.is_some() && text.ends_with(".parquet") => {
                let path = Path::new(text);
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(text);
                Arc::new(Table::open(stem, path)?)
            }
            None => {
                let known: Vec<&str> = catalog.tables().map(|t| t.name.as_str()).collect();
                return Err(Error::Bind(format!(
                    "no table is called '{text}'{}. Known tables: {}",
                    position(factor),
                    if known.is_empty() {
                        "none".into()
                    } else {
                        known.join(", ")
                    }
                )));
            }
        };
        let alias = match alias {
            Some(a) if !a.columns.is_empty() => {
                return Err(unsupported("column names in a table alias", factor));
            }
            Some(a) => a.name.value.clone(),
            None => table.name.clone(),
        };
        if self
            .sources
            .iter()
            .any(|s| s.alias.eq_ignore_ascii_case(&alias))
        {
            return Err(Error::Bind(format!(
                "the name '{alias}' is used twice in FROM. Give one of them an alias"
            )));
        }
        let width = table.schema.fields().len();
        self.sources.push(Source {
            table,
            alias,
            offset: self.width,
        });
        self.width += width;
        Ok(())
    }

    /// Which table a column position belongs to.
    fn source_of(&self, column: usize) -> usize {
        self.sources.partition_point(|s| s.offset <= column) - 1
    }

    fn columns_of(&self, source: &Source) -> Vec<(Expr, String)> {
        source
            .table
            .schema
            .fields()
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let e = Expr::column(source.offset + i, f.name(), f.data_type().clone());
                (e, f.name().clone())
            })
            .collect()
    }

    /// Finds a column by name. `None` when no table has it.
    fn find(&self, table: Option<&str>, name: &str) -> Result<Option<Expr>> {
        let mut matches = self
            .sources
            .iter()
            .filter(|s| table.is_none_or(|t| s.alias.eq_ignore_ascii_case(t)))
            .flat_map(|s| self.columns_of(s))
            .filter(|(_, n)| n.eq_ignore_ascii_case(name));
        let first = matches.next();
        if matches.next().is_some() {
            return Err(Error::Bind(format!(
                "column '{name}' is in more than one table. Write it as table.{name}"
            )));
        }
        Ok(first.map(|(e, _)| e))
    }
}

/// Joins the tables in the order written, except that a table with a join
/// condition to what is already joined goes before one without. Returns the plan
/// and the final position of every column.
fn join_tables(scope: &Scope, mut conditions: Vec<Expr>) -> (LogicalPlan, Vec<usize>) {
    let sources = &scope.sources;
    let scan = |i: usize| {
        let s = &sources[i];
        LogicalPlan::Scan(Scan {
            table: Arc::clone(&s.table),
            alias: s.alias.clone(),
            columns: (0..s.table.schema.fields().len()).collect(),
            filters: vec![],
            row_groups: None,
        })
    };
    let tables_in = |e: &Expr| -> BTreeSet<usize> {
        e.columns()
            .into_iter()
            .map(|c| scope.source_of(c))
            .collect()
    };
    // Splits an equality into the side over joined tables and the side over `next`.
    let as_key = |e: &Expr, joined: &BTreeSet<usize>, next: usize| -> Option<(Expr, Expr)> {
        let Expr::Binary {
            op: BinaryOp::Eq,
            left,
            right,
            ..
        } = e
        else {
            return None;
        };
        let (l, r) = (tables_in(left), tables_in(right));
        let only_next = BTreeSet::from([next]);
        let covers = |t: &BTreeSet<usize>| !t.is_empty() && t.is_subset(joined);
        if covers(&l) && r == only_next {
            Some((*left.clone(), *right.clone()))
        } else if covers(&r) && l == only_next {
            Some((*right.clone(), *left.clone()))
        } else {
            None
        }
    };

    let mut layout = vec![usize::MAX; scope.width];
    let mut width = 0;
    let mut place = |i: usize, layout: &mut Vec<usize>| {
        let count = sources[i].table.schema.fields().len();
        for c in 0..count {
            layout[sources[i].offset + c] = width + c;
        }
        width += count;
    };
    let mut joined = BTreeSet::from([0]);
    let mut remaining: Vec<usize> = (1..sources.len()).collect();
    let mut plan = scan(0);
    place(0, &mut layout);
    while !remaining.is_empty() {
        let connected = remaining
            .iter()
            .position(|&t| conditions.iter().any(|c| as_key(c, &joined, t).is_some()));
        let next = remaining.remove(connected.unwrap_or(0));
        let mut on = Vec::new();
        conditions.retain(|c| match as_key(c, &joined, next) {
            Some((l, r)) => {
                let offset = sources[next].offset;
                on.push((l.remap(&|c| layout[c]), r.remap(&|c| c - offset)));
                false
            }
            None => true,
        });
        plan = LogicalPlan::Join(Join {
            left: Box::new(plan),
            right: Box::new(scan(next)),
            on,
            build: BuildSide::Right,
        });
        place(next, &mut layout);
        joined.insert(next);
    }
    if let Some(predicate) = Expr::conjunction(conditions) {
        plan = LogicalPlan::Filter {
            input: Box::new(plan),
            predicate: predicate.remap(&|c| layout[c]),
        };
    }
    (plan, layout)
}

/// Rewrites an expression over the input into one over the output of grouping.
/// Aggregate number `k` was bound as column `width + k`.
fn after_grouping(e: Expr, groups: &[Expr], width: usize) -> Result<Expr> {
    e.replace(&mut |node| {
        if let Some(i) = groups.iter().position(|g| g == node) {
            return Ok(Some(Expr::column(i, node.to_string(), node.data_type())));
        }
        match node {
            Expr::Column { index, name, ty } if *index >= width => Ok(Some(Expr::column(
                groups.len() + index - width,
                name,
                ty.clone(),
            ))),
            Expr::Column { name, .. } => Err(Error::Bind(format!(
                "column '{name}' must be in GROUP BY or inside an aggregate"
            ))),
            _ => Ok(None),
        }
    })
}

struct OrderKey {
    output: usize,
    descending: bool,
    nulls_first: bool,
}

struct Binder<'a> {
    scope: &'a Scope,
    aliases: Vec<(String, &'a ast::Expr)>,
    /// `ORDER BY x` means the output called x, and elsewhere a column wins.
    aliases_first: bool,
    /// `None` where aggregates are not allowed.
    aggregates: Option<Vec<Aggregate>>,
    /// Aliases being expanded, to stop one from referring to itself.
    resolving: Vec<String>,
}

impl<'a> Binder<'a> {
    fn select_item(&mut self, item: &'a SelectItem, out: &mut Vec<(Expr, String)>) -> Result<()> {
        match item {
            SelectItem::UnnamedExpr(e) => {
                let bound = self.expr(e)?;
                let name = match &bound {
                    Expr::Column { name, .. } => name.clone(),
                    _ => e.to_string(),
                };
                out.push((bound, name));
            }
            SelectItem::ExprWithAlias { expr, alias } => {
                out.push((self.expr(expr)?, alias.value.clone()));
            }
            SelectItem::Wildcard(options) if options.to_string().is_empty() => {
                for source in &self.scope.sources {
                    out.extend(self.scope.columns_of(source));
                }
            }
            SelectItem::QualifiedWildcard(
                SelectItemQualifiedWildcardKind::ObjectName(name),
                options,
            ) if options.to_string().is_empty() => {
                let name = name.to_string();
                let source = self
                    .scope
                    .sources
                    .iter()
                    .find(|s| s.alias.eq_ignore_ascii_case(&name))
                    .ok_or_else(|| Error::Bind(format!("no table in FROM is called '{name}'")))?;
                out.extend(self.scope.columns_of(source));
            }
            other => return Err(unsupported("this in SELECT", other)),
        }
        Ok(())
    }

    fn group_by(
        &mut self,
        clause: &'a GroupByExpr,
        outputs: &[(Expr, String)],
    ) -> Result<Vec<Expr>> {
        let GroupByExpr::Expressions(exprs, modifiers) = clause else {
            return Err(unsupported("GROUP BY ALL", clause));
        };
        if !modifiers.is_empty() {
            return Err(unsupported("this GROUP BY modifier", clause));
        }
        let aggregates = self.aggregates.take();
        let mut groups = Vec::new();
        for e in exprs {
            let bound = match ordinal(e) {
                Some(n) => outputs
                    .get(n.wrapping_sub(1))
                    .map(|(e, _)| e.clone())
                    .ok_or_else(|| {
                        Error::Bind(format!("GROUP BY {n} is outside the SELECT list"))
                    })?,
                None => self.expr(e)?,
            };
            if bound.columns().iter().any(|&c| c >= self.scope.width) {
                return Err(Error::Bind("GROUP BY cannot contain an aggregate".into()));
            }
            if !groups.contains(&bound) {
                groups.push(bound);
            }
        }
        self.aggregates = aggregates;
        Ok(groups)
    }

    /// Finds the output column to sort by, adding a hidden one if none matches.
    fn order_key(
        &mut self,
        key: &'a ast::OrderByExpr,
        outputs: &mut Vec<(Expr, String)>,
        visible: usize,
    ) -> Result<OrderKey> {
        let output = match ordinal(&key.expr) {
            Some(n) if n >= 1 && n <= visible => n - 1,
            Some(n) => {
                return Err(Error::Bind(format!(
                    "ORDER BY {n} is outside the SELECT list"
                )));
            }
            None => {
                let bound = self.expr(&key.expr)?;
                match outputs.iter().position(|(e, _)| *e == bound) {
                    Some(i) => i,
                    None => {
                        outputs.push((bound, key.expr.to_string()));
                        outputs.len() - 1
                    }
                }
            }
        };
        if key.with_fill.is_some() || matches!(key.options.sort, Some(OrderBySort::Using(_))) {
            return Err(unsupported("this ORDER BY option", key));
        }
        Ok(OrderKey {
            output,
            descending: matches!(key.options.sort, Some(OrderBySort::Desc)),
            nulls_first: key.options.nulls_first.unwrap_or(false),
        })
    }

    fn expr(&mut self, e: &'a ast::Expr) -> Result<Expr> {
        use ast::Expr as Sql;
        Ok(match e {
            Sql::Nested(inner) => self.expr(inner)?,
            Sql::Identifier(ident) => self.name(&ident.value, e)?,
            Sql::CompoundIdentifier(parts) => match parts.as_slice() {
                [table, column] => self
                    .scope
                    .find(Some(&table.value), &column.value)?
                    .ok_or_else(|| no_column(e))?,
                _ => return Err(unsupported("a column name with more than two parts", e)),
            },
            Sql::Value(v) => literal(&v.value).ok_or_else(|| unsupported("this literal", e))?,
            Sql::TypedString(t) if t.data_type == ast::DataType::Date => match &t.value.value {
                Value::SingleQuotedString(s) => date(s)?,
                _ => return Err(unsupported("this literal", e)),
            },
            Sql::UnaryOp { op, expr } => {
                let inner = self.expr(expr)?;
                match op {
                    UnaryOperator::Not => {
                        Expr::Not(Box::new(inner.cast(&DataType::Boolean)?)).fold()?
                    }
                    UnaryOperator::Plus => inner,
                    UnaryOperator::Minus => negate(inner)?,
                    _ => return Err(unsupported("this operator", e)),
                }
            }
            Sql::BinaryOp { left, op, right } => self.binary(e, left, op, right)?,
            Sql::Between {
                expr,
                negated,
                low,
                high,
            } => {
                let value = self.expr(expr)?;
                let (low, high) = (self.expr(low)?, self.expr(high)?);
                let from = compare(BinaryOp::GtEq, value.clone(), low)?;
                let to = compare(BinaryOp::LtEq, value, high)?;
                negate_if(*negated, Expr::and(from, to)?)?
            }
            Sql::In {
                expr,
                target: InTarget::List(list),
                negated,
                global: false,
            } => {
                let mut value = self.expr(expr)?;
                let mut items = Vec::new();
                for item in list {
                    let item = self.expr(item)?;
                    let (_, item) = match_types(value.clone(), item)?;
                    items.push(item);
                }
                let mut ty = value.data_type();
                for item in &items {
                    ty = common_type(&ty, &item.data_type()).ok_or_else(|| {
                        Error::Bind(format!(
                            "the values in this IN list have different types: {e}"
                        ))
                    })?;
                }
                value = value.cast(&ty)?;
                Expr::InList {
                    expr: Box::new(value),
                    list: items
                        .into_iter()
                        .map(|i| i.cast(&ty))
                        .collect::<pw_expr::Result<_>>()?,
                    negated: *negated,
                }
                .fold()?
            }
            Sql::IsNull(inner) => is_null(self.expr(inner)?, false)?,
            Sql::IsNotNull(inner) => is_null(self.expr(inner)?, true)?,
            Sql::Like {
                negated,
                any: false,
                expr,
                pattern,
                escape_char: None,
            } => {
                let value = self.expr(expr)?;
                let Expr::Literal {
                    value: Scalar::Utf8(pattern),
                    ..
                } = self.expr(pattern)?
                else {
                    return Err(unsupported(
                        "LIKE with a pattern that is not a string literal",
                        e,
                    ));
                };
                if value.data_type() != DataType::Utf8 {
                    return Err(Error::Bind(format!(
                        "LIKE needs text on its left side: {e}"
                    )));
                }
                Expr::Like {
                    expr: Box::new(value),
                    pattern: LikePattern::new(&pattern),
                    negated: *negated,
                }
                .fold()?
            }
            Sql::Case {
                operand,
                conditions,
                else_result,
                ..
            } => {
                let operand = operand.as_ref().map(|o| self.expr(o)).transpose()?;
                let mut branches = Vec::new();
                for branch in conditions {
                    let when = self.expr(&branch.condition)?;
                    let when = match &operand {
                        Some(o) => compare(BinaryOp::Eq, o.clone(), when)?,
                        None => when.cast(&DataType::Boolean)?,
                    };
                    branches.push((when, self.expr(&branch.result)?));
                }
                let otherwise = match else_result {
                    Some(e) => self.expr(e)?,
                    None => Expr::literal(Scalar::Null),
                };
                let mut ty = otherwise.data_type();
                for (_, then) in &branches {
                    ty = common_type(&ty, &then.data_type()).ok_or_else(|| {
                        Error::Bind(format!(
                            "the results of this CASE have different types: {e}"
                        ))
                    })?;
                }
                if ty == DataType::Null {
                    ty = DataType::Int32;
                }
                Expr::Case {
                    branches: branches
                        .into_iter()
                        .map(|(w, t)| Ok((w, t.cast(&ty)?)))
                        .collect::<Result<_>>()?,
                    otherwise: Box::new(otherwise.cast(&ty)?),
                    ty,
                }
                .fold()?
            }
            Sql::Function(f) => self.aggregate(e, f)?,
            Sql::Interval(_) => {
                return Err(unsupported("INTERVAL that is not added to a date", e));
            }
            Sql::Subquery(_)
            | Sql::Exists { .. }
            | Sql::In {
                target: InTarget::Subquery(_),
                ..
            } => {
                return Err(unsupported("a subquery", e));
            }
            other => return Err(unsupported("this expression", other)),
        })
    }

    fn name(&mut self, name: &str, node: &ast::Expr) -> Result<Expr> {
        let alias = self
            .aliases
            .iter()
            .find(|(a, _)| a.eq_ignore_ascii_case(name) && !self.resolving.contains(a))
            .cloned();
        if !self.aliases_first || alias.is_none() {
            if let Some(column) = self.scope.find(None, name)? {
                return Ok(column);
            }
        }
        let (alias, expr) = alias.ok_or_else(|| no_column(node))?;
        self.resolving.push(alias);
        let bound = self.expr(expr);
        self.resolving.pop();
        bound
    }

    fn binary(
        &mut self,
        node: &'a ast::Expr,
        left: &'a ast::Expr,
        op: &BinaryOperator,
        right: &'a ast::Expr,
    ) -> Result<Expr> {
        let op = match op {
            BinaryOperator::Plus => BinaryOp::Add,
            BinaryOperator::Minus => BinaryOp::Sub,
            BinaryOperator::Multiply => BinaryOp::Mul,
            BinaryOperator::Divide => BinaryOp::Div,
            BinaryOperator::Eq => BinaryOp::Eq,
            BinaryOperator::NotEq => BinaryOp::NotEq,
            BinaryOperator::Lt => BinaryOp::Lt,
            BinaryOperator::LtEq => BinaryOp::LtEq,
            BinaryOperator::Gt => BinaryOp::Gt,
            BinaryOperator::GtEq => BinaryOp::GtEq,
            BinaryOperator::And => BinaryOp::And,
            BinaryOperator::Or => BinaryOp::Or,
            _ => return Err(unsupported("this operator", node)),
        };
        // Date plus or minus an interval, or a whole number of days.
        if matches!(op, BinaryOp::Add | BinaryOp::Sub) {
            let interval = match (left, right) {
                (date, ast::Expr::Interval(i)) => Some((date, i)),
                (ast::Expr::Interval(i), date) if op == BinaryOp::Add => Some((date, i)),
                _ => None,
            };
            if let Some((date, interval)) = interval {
                let (months, days) = interval_parts(interval, node)?;
                let sign = if op == BinaryOp::Sub { -1 } else { 1 };
                return add_interval(self.expr(date)?, sign * months, sign * days, node);
            }
        }
        let (l, r) = (self.expr(left)?, self.expr(right)?);
        if op.is_comparison() {
            compare(op, l, r)
        } else {
            Ok(Expr::binary(op, l, r)?)
        }
    }

    fn aggregate(&mut self, node: &'a ast::Expr, f: &'a ast::Function) -> Result<Expr> {
        let name = f.name.to_string().to_lowercase();
        let plain = f.filter.is_none()
            && f.over.is_none()
            && f.null_treatment.is_none()
            && f.within_group.is_empty()
            && matches!(f.parameters, FunctionArguments::None);
        let FunctionArguments::List(list) = &f.args else {
            return Err(unsupported("this function", node));
        };
        if !plain || list.duplicate_treatment.is_some() || !list.clauses.is_empty() {
            return Err(unsupported(
                "an aggregate with DISTINCT, FILTER, OVER or similar",
                node,
            ));
        }
        let args: Vec<&FunctionArgExpr> = list
            .args
            .iter()
            .filter_map(|a| match a {
                FunctionArg::Unnamed(e) => Some(e),
                _ => None,
            })
            .collect();
        let function = match (name.as_str(), args.as_slice()) {
            ("count", [FunctionArgExpr::Wildcard] | []) if list.args.len() == args.len() => {
                AggregateFunction::CountStar
            }
            ("count", [_]) => AggregateFunction::Count,
            ("sum", [_]) => AggregateFunction::Sum,
            ("avg", [_]) => AggregateFunction::Avg,
            ("min", [_]) => AggregateFunction::Min,
            ("max", [_]) => AggregateFunction::Max,
            _ => return Err(unsupported("this function", node)),
        };
        // Taking the list here also rejects an aggregate inside an aggregate.
        let Some(mut found) = self.aggregates.take() else {
            return Err(Error::Bind(format!(
                "an aggregate is not allowed here{}: {node}",
                position(node)
            )));
        };
        let input = match (function, args.as_slice()) {
            (AggregateFunction::CountStar, _) => Ok(None),
            (_, [FunctionArgExpr::Expr(e)]) => self.expr(e).map(Some),
            _ => Err(unsupported("this function argument", node)),
        };
        let aggregate = input.and_then(|i| Ok(Aggregate::new(function, i)?));
        let aggregate = match aggregate {
            Ok(a) => a,
            Err(e) => return Err(e),
        };
        let index = found
            .iter()
            .position(|a| *a == aggregate)
            .unwrap_or_else(|| {
                found.push(aggregate.clone());
                found.len() - 1
            });
        self.aggregates = Some(found);
        Ok(Expr::column(
            self.scope.width + index,
            aggregate.to_string(),
            aggregate.ty,
        ))
    }
}

fn no_column(node: &ast::Expr) -> Error {
    Error::Bind(format!("no column is called '{node}'{}", position(node)))
}

/// `ORDER BY 2` and `GROUP BY 2` mean the second output column.
fn ordinal(e: &ast::Expr) -> Option<usize> {
    match e {
        ast::Expr::Value(v) => match &v.value {
            Value::Number(text, _) => text.parse().ok(),
            _ => None,
        },
        _ => None,
    }
}

fn literal(value: &Value) -> Option<Expr> {
    let scalar = match value {
        Value::Null => Scalar::Null,
        Value::Boolean(b) => Scalar::Boolean(*b),
        Value::SingleQuotedString(s) => Scalar::Utf8(s.clone()),
        Value::Number(text, false) => number(text)?,
        _ => return None,
    };
    Some(Expr::literal(scalar))
}

/// `7` is an integer, `0.05` an exact decimal, and `1e3` a double.
fn number(text: &str) -> Option<Scalar> {
    if text.contains(['e', 'E']) {
        return text.parse().ok().map(Scalar::Float64);
    }
    let Some((whole, fraction)) = text.split_once('.') else {
        return match text.parse::<i64>() {
            Ok(v) => Some(i32::try_from(v).map_or(Scalar::Int64(v), Scalar::Int32)),
            Err(_) => decimal(text, ""),
        };
    };
    decimal(whole, fraction)
}

fn decimal(whole: &str, fraction: &str) -> Option<Scalar> {
    let whole = whole.trim_start_matches('0');
    let digits = (whole.len().max(1) + fraction.len()) as u8;
    if digits > pw_expr::MAX_PRECISION {
        return None;
    }
    let value = format!("0{whole}{fraction}").parse().ok()?;
    Some(Scalar::Decimal(value, digits, fraction.len() as i8))
}

fn date(text: &str) -> Result<Expr> {
    let text = text.trim();
    let days = pw_expr::parse_date(text)
        .ok_or_else(|| Error::Bind(format!("'{text}' is not a date in the form YYYY-MM-DD")))?;
    Ok(Expr::literal(Scalar::Date(days)))
}

fn negate(e: Expr) -> Result<Expr> {
    if !pw_expr::is_numeric(&e.data_type()) && e.data_type() != DataType::Null {
        return Err(Error::Bind(format!("cannot negate {e}")));
    }
    Ok(Expr::Negate(Box::new(e)).fold()?)
}

fn negate_if(negated: bool, e: Expr) -> Result<Expr> {
    if negated {
        Ok(Expr::Not(Box::new(e)).fold()?)
    } else {
        Ok(e)
    }
}

fn is_null(e: Expr, negated: bool) -> Result<Expr> {
    Ok(Expr::IsNull {
        expr: Box::new(e),
        negated,
    }
    .fold()?)
}

/// Reads a string literal as a date when it is compared with one.
fn match_types(l: Expr, r: Expr) -> Result<(Expr, Expr)> {
    match (&l, &r) {
        (
            Expr::Literal {
                value: Scalar::Utf8(s),
                ..
            },
            other,
        ) if other.data_type() == DataType::Date32 => Ok((date(s)?, r)),
        (
            other,
            Expr::Literal {
                value: Scalar::Utf8(s),
                ..
            },
        ) if other.data_type() == DataType::Date32 => {
            let r = date(s)?;
            Ok((l, r))
        }
        _ => Ok((l, r)),
    }
}

fn compare(op: BinaryOp, l: Expr, r: Expr) -> Result<Expr> {
    let (l, r) = match_types(l, r)?;
    Ok(Expr::binary(op, l, r)?)
}

fn add_interval(e: Expr, months: i32, days: i32, node: &ast::Expr) -> Result<Expr> {
    if e.data_type() != DataType::Date32 {
        return Err(unsupported(
            "an interval added to something other than a date",
            node,
        ));
    }
    Ok(Expr::AddInterval {
        expr: Box::new(e),
        months,
        days,
    }
    .fold()?)
}

/// Months and days in an interval such as `INTERVAL '3' MONTH`.
fn interval_parts(interval: &ast::Interval, node: &ast::Expr) -> Result<(i32, i32)> {
    let bad = || {
        unsupported(
            "this interval (use whole days, weeks, months or years)",
            node,
        )
    };
    let text = match interval.value.as_ref() {
        ast::Expr::Value(v) => match &v.value {
            Value::SingleQuotedString(s) => s.trim().to_lowercase(),
            Value::Number(n, _) => n.clone(),
            _ => return Err(bad()),
        },
        _ => return Err(bad()),
    };
    let (count, unit) = match (&interval.leading_field, text.split_once(' ')) {
        (Some(field), None) => (
            text.as_str(),
            match field {
                DateTimeField::Day | DateTimeField::Days => "day",
                DateTimeField::Week(None) | DateTimeField::Weeks => "week",
                DateTimeField::Month | DateTimeField::Months => "month",
                DateTimeField::Year | DateTimeField::Years => "year",
                _ => return Err(bad()),
            },
        ),
        (None, Some((count, unit))) => (count, unit.trim().trim_end_matches('s')),
        _ => return Err(bad()),
    };
    let count: i32 = count.parse().map_err(|_| bad())?;
    let times = |n: i32| count.checked_mul(n).ok_or_else(bad);
    match unit {
        "day" => Ok((0, count)),
        "week" => Ok((0, times(7)?)),
        "month" => Ok((count, 0)),
        "year" => Ok((times(12)?, 0)),
        _ => Err(bad()),
    }
}
