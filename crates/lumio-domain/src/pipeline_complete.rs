//! Operator suggestions for the Pipeline Builder's "add field" rows: given a stage's operator and
//! the tree depth of the row inside its body, which extra `$`-operators to offer alongside field
//! names. A heuristic, not a per-stage grammar: `$gt`/`$in` under a field inside `$match`,
//! `$sum`/`$avg` under an output field inside `$group`. Port of `pipelineComplete.ts`.

use std::sync::LazyLock;

use crate::mongo_ops::{OpEntry, EXPR_OPERATORS, QUERY_OPERATORS};

static ROOT_MATCH_OPERATORS: LazyLock<Vec<OpEntry>> = LazyLock::new(|| {
    QUERY_OPERATORS.iter().filter(|o| matches!(o.label, "$and" | "$or" | "$nor" | "$expr")).copied().collect()
});

/// Stages whose nested condition objects use query operators.
const QUERY_OPERATOR_STAGES: &[&str] = &["$match"];
/// Stages whose nested expression objects use aggregation expression operators.
const EXPR_OPERATOR_STAGES: &[&str] = &["$group", "$project", "$addFields", "$set", "$bucket", "$replaceRoot"];

pub fn operator_suggestions_for(stage_name: &str, depth: usize) -> &'static [OpEntry] {
    if depth == 0 {
        return if stage_name == "$match" { &ROOT_MATCH_OPERATORS } else { &[] };
    }
    if QUERY_OPERATOR_STAGES.contains(&stage_name) {
        QUERY_OPERATORS
    } else if EXPR_OPERATOR_STAGES.contains(&stage_name) {
        EXPR_OPERATORS
    } else {
        &[]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(xs: &[OpEntry]) -> Vec<&str> {
        xs.iter().map(|o| o.label).collect()
    }

    #[test]
    fn match_at_depth_0_offers_only_root_logical_operators() {
        assert_eq!(labels(operator_suggestions_for("$match", 0)), ["$and", "$or", "$nor", "$expr"]);
    }

    #[test]
    fn match_at_depth_1_offers_the_full_query_operator_pool() {
        let l = labels(operator_suggestions_for("$match", 1));
        for x in ["$gt", "$in", "$exists"] {
            assert!(l.contains(&x));
        }
    }

    #[test]
    fn expression_stages_at_depth_1_offer_expression_operators() {
        for stage in ["$group", "$project", "$addFields", "$set", "$bucket", "$replaceRoot"] {
            let l = labels(operator_suggestions_for(stage, 1));
            assert!(l.contains(&"$sum") && l.contains(&"$cond"));
        }
    }

    #[test]
    fn stages_with_no_operator_vocabulary_offer_nothing() {
        for stage in
            ["$sort", "$limit", "$skip", "$unwind", "$count", "$sample", "$out", "$merge", "$unset", "$sortByCount", "$facet"]
        {
            assert!(operator_suggestions_for(stage, 0).is_empty());
            assert!(operator_suggestions_for(stage, 1).is_empty());
        }
    }

    #[test]
    fn non_match_stages_offer_nothing_at_depth_0() {
        assert!(operator_suggestions_for("$group", 0).is_empty());
    }
}
