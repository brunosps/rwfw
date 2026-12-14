//! Outbound budgets (R21): the calls to a provider, shared by every instance. The guide is
//! `docs/LIMITS.md`.

mod declaration;

pub use declaration::{BudgetDeclaration, SpendPeriod};
