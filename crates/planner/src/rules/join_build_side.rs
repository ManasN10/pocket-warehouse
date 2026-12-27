use pw_catalog::Catalog;

use super::{OptimizerRule, rewrite};
use crate::plan::{BuildSide, Join};
use crate::{LogicalPlan, Result, estimated_rows};

/// Loads the side with fewer estimated rows into the hash table. Without this
/// rule the right side is always loaded.
pub struct JoinBuildSide;

impl OptimizerRule for JoinBuildSide {
    fn name(&self) -> &str {
        "join_build_side"
    }

    fn apply(&self, plan: LogicalPlan, _: &Catalog) -> Result<LogicalPlan> {
        rewrite(plan, &mut |plan| match plan {
            LogicalPlan::Join(join) => {
                let build = if estimated_rows(&join.left) < estimated_rows(&join.right) {
                    BuildSide::Left
                } else {
                    BuildSide::Right
                };
                LogicalPlan::Join(Join { build, ..join })
            }
            other => other,
        })
    }
}
