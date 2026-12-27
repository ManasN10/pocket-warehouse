use std::fmt::Write;
use std::time::Duration;

use crate::QueryResult;

/// The text of `EXPLAIN ANALYZE`: each operator with its rows and its own time.
pub fn render_profile(result: &QueryResult) -> String {
    let profile = &result.profile;
    let total = result.total.as_secs_f64().max(f64::EPSILON);
    let mut out = String::new();
    let mut line = |time: Duration, rows: Option<u64>, text: &str| {
        let seconds = time.as_secs_f64();
        let rows = rows.map_or(String::new(), |r| r.to_string());
        let _ = writeln!(
            out,
            "{:>9.2} ms {:>5.1}% {:>12}  {}",
            seconds * 1e3,
            seconds / total * 100.0,
            rows,
            text
        );
    };
    line(result.planning, None, "Plan and optimize");
    line(profile.setup, None, "Set up");
    for node in &profile.nodes {
        let mut text = "  ".repeat(node.depth) + &node.description;
        if node.row_groups_read > 0 {
            text += &format!(" read={:.1}MB", node.bytes_read as f64 / 1e6);
        }
        line(node.time, Some(node.rows), &text);
    }
    line(profile.idle, None, "Idle workers");
    let _ = writeln!(
        out,
        "{:>9.2} ms total, {} thread(s), {:.1} MB peak in joins, groups and sorts",
        total * 1e3,
        profile.threads,
        profile.peak_memory as f64 / 1e6
    );
    format!("     Time       %          Rows  Operator\n{out}")
}
