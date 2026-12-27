//! Rewrites that keep a plan's answer and lower its cost. Each can be switched
//! off by name, which is how the benchmark measures what it is worth.

mod column_pruning;
mod join_build_side;
mod predicate_pushdown;
mod row_group_skipping;

pub use column_pruning::ColumnPruning;
pub use join_build_side::JoinBuildSide;
pub use predicate_pushdown::PredicatePushdown;
pub use row_group_skipping::RowGroupSkipping;

use pw_catalog::Catalog;

use crate::{Error, LogicalPlan, Result};

pub trait OptimizerRule {
    /// The name that `--disable-rule` takes.
    fn name(&self) -> &str;
    fn apply(&self, plan: LogicalPlan, catalog: &Catalog) -> Result<LogicalPlan>;
}

/// Passes every node through `f`, inputs first.
fn rewrite(
    plan: LogicalPlan,
    f: &mut impl FnMut(LogicalPlan) -> LogicalPlan,
) -> Result<LogicalPlan> {
    let plan = plan.map_children(&mut |c| rewrite(c, f))?;
    Ok(f(plan))
}

/// Every rule, in the order they run. Later rules use what earlier ones moved.
pub fn default_rules() -> Vec<Box<dyn OptimizerRule>> {
    vec![
        Box::new(PredicatePushdown),
        Box::new(RowGroupSkipping),
        Box::new(JoinBuildSide),
        Box::new(ColumnPruning),
    ]
}

/// Runs every rule that is not named in `disabled`.
pub fn optimize(plan: LogicalPlan, catalog: &Catalog, disabled: &[String]) -> Result<LogicalPlan> {
    let rules = default_rules();
    if let Some(unknown) = disabled
        .iter()
        .find(|d| rules.iter().all(|r| r.name() != d.as_str()))
    {
        let names: Vec<&str> = rules.iter().map(|r| r.name()).collect();
        return Err(Error::Bind(format!(
            "no optimizer rule is called '{unknown}'. The rules are {}",
            names.join(", ")
        )));
    }
    rules
        .iter()
        .filter(|r| disabled.iter().all(|d| d != r.name()))
        .try_fold(plan, |plan, rule| rule.apply(plan, catalog))
}
