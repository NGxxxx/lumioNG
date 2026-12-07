//! How much friction a destructive operation needs, and the confirm dialog's content as message
//! keys. Port of `confirmPolicy.ts`.
use crate::environment::Environment;
use crate::json_util::locale_en;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestructiveOp {
    DeleteOne,
    DeleteMany,
    UpdateMany,
    DropCollection,
    Truncate,
    DropIndex,
    DropDatabase,
    Script,
    KillOp,
    SetValidator,
    Sync,
    SearchIndexWrite,
    StorePlaintext,
    CreateDataKey,
}

impl DestructiveOp {
    pub const ALL: [DestructiveOp; 14] = [
        DestructiveOp::DeleteOne,
        DestructiveOp::DeleteMany,
        DestructiveOp::UpdateMany,
        DestructiveOp::DropCollection,
        DestructiveOp::Truncate,
        DestructiveOp::DropIndex,
        DestructiveOp::DropDatabase,
        DestructiveOp::Script,
        DestructiveOp::KillOp,
        DestructiveOp::SetValidator,
        DestructiveOp::Sync,
        DestructiveOp::SearchIndexWrite,
        DestructiveOp::StorePlaintext,
        DestructiveOp::CreateDataKey,
    ];

    /// Legacy id (message key suffix).
    pub fn as_str(self) -> &'static str {
        match self {
            DestructiveOp::DeleteOne => "deleteOne",
            DestructiveOp::DeleteMany => "deleteMany",
            DestructiveOp::UpdateMany => "updateMany",
            DestructiveOp::DropCollection => "dropCollection",
            DestructiveOp::Truncate => "truncate",
            DestructiveOp::DropIndex => "dropIndex",
            DestructiveOp::DropDatabase => "dropDatabase",
            DestructiveOp::Script => "script",
            DestructiveOp::KillOp => "killOp",
            DestructiveOp::SetValidator => "setValidator",
            DestructiveOp::Sync => "sync",
            DestructiveOp::SearchIndexWrite => "searchIndexWrite",
            DestructiveOp::StorePlaintext => "storePlaintext",
            DestructiveOp::CreateDataKey => "createDataKey",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmLevel {
    None,
    Confirm,
    /// The user types a name (collection, database, index, opid).
    Type,
}

/// How much friction an operation needs before it runs (spec §2.1).
pub fn confirm_level(env: Environment, op: DestructiveOp, count: Option<u64>) -> ConfirmLevel {
    use DestructiveOp as O;
    let prod = env == Environment::Prod;
    match op {
        O::DeleteOne | O::Script => ConfirmLevel::Confirm,
        O::SetValidator | O::SearchIndexWrite | O::CreateDataKey => {
            if prod {
                ConfirmLevel::Confirm
            } else {
                ConfirmLevel::None
            }
        }
        O::DeleteMany | O::UpdateMany => {
            if prod || count.is_none() {
                ConfirmLevel::Type
            } else {
                ConfirmLevel::Confirm
            }
        }
        O::KillOp | O::Sync | O::StorePlaintext => {
            if prod {
                ConfirmLevel::Type
            } else {
                ConfirmLevel::Confirm
            }
        }
        O::DropCollection | O::Truncate | O::DropIndex | O::DropDatabase => ConfirmLevel::Type,
    }
}

/// Whether "Don't ask again" may apply; PROD scripts always confirm.
pub fn can_suppress(env: Environment, op: DestructiveOp) -> bool {
    !(env == Environment::Prod && op == DestructiveOp::Script)
}

/// What the operation acts on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DestructiveTarget {
    pub db: String,
    pub coll: Option<String>,
    pub index: Option<String>,
    pub colls: Vec<String>,
    pub opid: Option<String>,
}

/// Dialog content as message keys (the UI translates them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestructiveDescription {
    pub title_key: String,
    pub action_key: String,
    pub count_text: Option<String>,
    pub irreversible: bool,
    pub expected_name: Option<String>,
    pub count: Option<u64>,
}

pub fn describe_destructive(
    op: DestructiveOp,
    target: &DestructiveTarget,
    count: Option<u64>,
    level: ConfirmLevel,
    undoable: bool,
) -> DestructiveDescription {
    use DestructiveOp as O;
    let many = target.colls.len() > 1 && matches!(op, O::DropCollection | O::Truncate);
    let expected_name = (level == ConfirmLevel::Type)
        .then(|| {
            if op == O::DropDatabase || many {
                Some(target.db.clone())
            } else if op == O::DropIndex {
                target.index.clone()
            } else if op == O::KillOp {
                target.opid.clone()
            } else {
                target.coll.clone()
            }
        })
        .flatten();
    let title_key = match (many, op) {
        (true, O::DropCollection) => "destructive_title_dropCollections".to_string(),
        (true, _) => "destructive_title_truncateMany".to_string(),
        _ => format!("destructive_title_{}", op.as_str()),
    };
    DestructiveDescription {
        title_key,
        action_key: format!("destructive_action_{}", op.as_str()),
        count_text: count.map(|c| locale_en(c as f64)),
        irreversible: !undoable,
        expected_name,
        count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ConfirmLevel::{Confirm as C, None as N, Type as T};
    use DestructiveOp as O;

    const ENVS: [Environment; 4] = [Environment::Unset, Environment::Dev, Environment::Staging, Environment::Prod];

    /// Every cell of spec §2.1 (count known). Columns: "", dev, staging, prod.
    const TABLE: [(DestructiveOp, [ConfirmLevel; 4]); 14] = [
        (O::DeleteOne, [C, C, C, C]),
        (O::DeleteMany, [C, C, C, T]),
        (O::UpdateMany, [C, C, C, T]),
        (O::DropCollection, [T, T, T, T]),
        (O::Truncate, [T, T, T, T]),
        (O::DropIndex, [T, T, T, T]),
        (O::DropDatabase, [T, T, T, T]),
        (O::Script, [C, C, C, C]),
        (O::KillOp, [C, C, C, T]),
        (O::SetValidator, [N, N, N, C]),
        (O::Sync, [C, C, C, T]),
        (O::SearchIndexWrite, [N, N, N, C]),
        (O::StorePlaintext, [C, C, C, T]),
        (O::CreateDataKey, [N, N, N, C]),
    ];

    #[test]
    fn spec_table_with_known_count() {
        for (op, row) in TABLE {
            for (i, env) in ENVS.into_iter().enumerate() {
                assert_eq!(confirm_level(env, op, Some(5)), row[i], "{} in {:?}", op.as_str(), env);
            }
        }
        assert_eq!(TABLE.len(), DestructiveOp::ALL.len());
    }

    #[test]
    fn unknown_count_escalates_counted_ops() {
        for env in ENVS {
            for op in [O::DeleteMany, O::UpdateMany] {
                assert_eq!(confirm_level(env, op, None), T);
            }
        }
    }

    #[test]
    fn delete_one_and_script_never_type() {
        for env in ENVS {
            assert_ne!(confirm_level(env, O::DeleteOne, None), T);
            assert_ne!(confirm_level(env, O::Script, None), T);
        }
    }

    #[test]
    fn only_prod_scripts_cannot_be_suppressed() {
        assert!(!can_suppress(Environment::Prod, O::Script));
        for env in [Environment::Unset, Environment::Dev, Environment::Staging] {
            assert!(can_suppress(env, O::Script));
        }
        assert!(can_suppress(Environment::Prod, O::DeleteMany));
    }

    fn t(db: &str, coll: Option<&str>) -> DestructiveTarget {
        DestructiveTarget { db: db.into(), coll: coll.map(String::from), ..DestructiveTarget::default() }
    }

    #[test]
    fn delete_many_on_prod() {
        assert_eq!(
            describe_destructive(O::DeleteMany, &t("shop", Some("orders")), Some(1204), T, true),
            DestructiveDescription {
                title_key: "destructive_title_deleteMany".into(),
                action_key: "destructive_action_deleteMany".into(),
                count_text: Some("1,204".into()),
                irreversible: false,
                expected_name: Some("orders".into()),
                count: Some(1204),
            }
        );
    }

    #[test]
    fn not_undoable_and_unknown_count() {
        let d = describe_destructive(O::DeleteMany, &t("shop", Some("orders")), None, T, false);
        assert!(d.irreversible);
        assert_eq!(d.count_text, None);
        assert_eq!(d.count, None);
    }

    #[test]
    fn expected_name_per_op() {
        let name = |op, target: DestructiveTarget, count, level| describe_destructive(op, &target, count, level, false).expected_name;
        assert_eq!(name(O::DropDatabase, t("shop", None), None, T).as_deref(), Some("shop"));
        let idx = DestructiveTarget { index: Some("a_1".into()), ..t("s", Some("c")) };
        assert_eq!(name(O::DropIndex, idx, None, T).as_deref(), Some("a_1"));
        assert_eq!(name(O::Truncate, t("s", Some("c")), Some(3), T).as_deref(), Some("c"));
        assert_eq!(name(O::DropCollection, t("s", Some("c")), Some(3), T).as_deref(), Some("c"));
        assert_eq!(name(O::DeleteOne, t("s", Some("c")), Some(1), C), None);
        assert_eq!(name(O::DeleteMany, t("s", Some("c")), Some(3), C), None);
    }

    #[test]
    fn several_collections() {
        let many = DestructiveTarget { colls: vec!["a".into(), "b".into()], ..t("shop", None) };
        let d = describe_destructive(O::DropCollection, &many, Some(7), T, false);
        assert_eq!(d.title_key, "destructive_title_dropCollections");
        assert_eq!(d.expected_name.as_deref(), Some("shop"));
        assert_eq!(describe_destructive(O::Truncate, &many, Some(7), T, false).title_key, "destructive_title_truncateMany");
    }

    #[test]
    fn kill_op() {
        assert_eq!(confirm_level(Environment::Staging, O::KillOp, None), C);
        assert_eq!(confirm_level(Environment::Prod, O::KillOp, None), T);
        let target = DestructiveTarget { opid: Some("4411".into()), ..t("admin", None) };
        assert_eq!(describe_destructive(O::KillOp, &target, None, T, false).expected_name.as_deref(), Some("4411"));
    }
}
