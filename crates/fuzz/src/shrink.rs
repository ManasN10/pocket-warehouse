//! Makes a failing case as small as it can while it still fails.

use crate::generate::RandomQuery;
use crate::tables::RandomTable;

#[derive(Debug, Clone)]
pub struct Case {
    pub query: RandomQuery,
    pub tables: Vec<RandomTable>,
}

/// Repeats every cut that keeps the case failing, until none does.
pub fn shrink(mut case: Case, fails: &mut dyn FnMut(&Case) -> bool) -> Case {
    loop {
        let smaller = cuts(&case).into_iter().find(|c| fails(c));
        match smaller {
            Some(c) => case = c,
            None => return case,
        }
    }
}

fn cuts(case: &Case) -> Vec<Case> {
    let mut out = Vec::new();
    let mut with = |change: &dyn Fn(&mut Case)| {
        let mut c = case.clone();
        change(&mut c);
        out.push(c);
    };
    let q = &case.query;
    // Large cuts to the data first, since they make later tries faster.
    for (i, table) in case.tables.iter().enumerate() {
        let rows = table.rows.num_rows();
        let mut size = rows.div_ceil(2);
        while size > 0 && rows > 0 {
            for from in (0..rows).step_by(size).take(16) {
                with(&|c| {
                    let t = &mut c.tables[i].rows;
                    let end = (from + size).min(rows);
                    let parts = [t.slice(0, from), t.slice(end, rows - end)];
                    if let Ok(rest) = arrow::compute::concat_batches(&t.schema(), &parts) {
                        *t = rest;
                    }
                });
            }
            if size == 1 {
                break;
            }
            size /= 2;
        }
    }
    if q.limit.is_some() {
        with(&|c| c.query.limit = None);
    }
    if q.explicit_join {
        with(&|c| c.query.explicit_join = false);
    }
    for i in 0..q.filters.len() {
        with(&|c| drop(c.query.filters.remove(i)));
    }
    for i in 0..q.having.len() {
        with(&|c| drop(c.query.having.remove(i)));
    }
    for i in 0..q.order.len() {
        if q.limit.is_none() || q.order.len() > 1 {
            with(&|c| {
                c.query.order.remove(i);
            });
        }
    }
    for i in 0..q.select.len() {
        if q.select.len() > 1 && q.order.iter().all(|(c, _)| *c != i) {
            with(&|c| {
                let dropped = c.query.select.remove(i);
                if let Some(group) = &mut c.query.group {
                    group.retain(|g| *g != dropped);
                }
                for (column, _) in &mut c.query.order {
                    *column -= usize::from(*column > i);
                }
            });
        }
    }
    for i in 0..q.from.len() {
        let alias = format!("{}.", q.from[i].0);
        let used = |s: &String| s.contains(&alias);
        if q.from.len() > 1 && !q.select.iter().any(used) && !q.filters.iter().any(used) {
            with(&|c| drop(c.query.from.remove(i)));
        }
    }
    out
}
