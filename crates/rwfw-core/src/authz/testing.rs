//! What an app's tests check of its policies.
//!
//! `matrix` is ready; stage C writes the rest of the harness over `filter_vs_find`.

use super::{Authz, Load, Named, Policy};
use crate::error::AppError;
use crate::sql::{Sql, sql};

/// The matrix role × action, by name, for a snapshot: a renamed variant breaks the app's test.
pub fn matrix<P: Policy>() -> Vec<(&'static str, Vec<(&'static str, bool)>)> {
    <P::Role as Named>::ALL
        .iter()
        .map(|role| {
            let row = <P::Action as Named>::ALL
                .iter()
                .map(|action| (action.name(), P::allows(*role, *action)))
                .collect();
            (role.name(), row)
        })
        .collect()
}

/// A row where [`Authz::filter`] and [`Authz::find`] disagree.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disagreement<I> {
    pub id: I,
    /// What the filter says: the row is in the list.
    pub in_filter: bool,
    /// What the check says: `find` lets the principal through.
    pub found: bool,
}

/// Compare `authz.filter::<P>(.., action)` with `authz.find::<P>(.., action)` on every row of
/// the type's table, for the principal of `authz`: the rows where they differ, none when they
/// agree. A `find` that fails for another reason than a refusal fails the comparison.
///
/// The public `assert_filter_matches` of stage C is this, for each user of a test.
#[doc(hidden)]
pub async fn filter_vs_find<P: Load>(
    authz: &Authz,
    db: &impl sea_orm::ConnectionTrait,
    action: P::Action,
) -> Result<Vec<Disagreement<P::Id>>, AppError> {
    let table = Sql::ident(P::TABLE);
    let column = Sql::ident(P::ID_COLUMN);
    let mut rows = Vec::new();
    for row in sql!("SELECT {column} AS rwfw_id FROM {table}")
        .all(db)
        .await?
    {
        rows.push(<P::Id as super::AuthzId>::read(&row, "rwfw_id")?);
    }
    let condition = authz.filter::<P>("rwfw_cmp", action);
    let mut listed = std::collections::HashSet::new();
    let query =
        sql!("SELECT rwfw_cmp.{column} AS rwfw_id FROM {table} AS rwfw_cmp WHERE {condition}");
    for row in query.all(db).await? {
        listed.insert(<P::Id as super::AuthzId>::read(&row, "rwfw_id")?);
    }
    let mut differences = Vec::new();
    for id in rows {
        let found = match authz.find::<P>(db, id.clone(), action).await {
            Ok(_) => true,
            Err(error) if error.parts().0.is_server_error() => return Err(error),
            Err(_) => false,
        };
        let in_filter = listed.contains(&id);
        if found != in_filter {
            differences.push(Disagreement {
                id,
                in_filter,
                found,
            });
        }
    }
    Ok(differences)
}
