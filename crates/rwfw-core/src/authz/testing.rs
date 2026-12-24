//! What an app's tests check of its policies.
//!
//! **Stage 0 of R33:** the signatures. Stage C writes them.

use super::{Named, Policy};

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
