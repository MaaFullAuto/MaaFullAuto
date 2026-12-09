//! Durable daily control/state machine. Pure queries never claim an opportunity or consume an intent.
pub mod audit;
pub mod compose;
pub mod queue;

mod cancellation;
mod control;
mod definition;
mod dispatch;
mod model;
mod outcome;
mod production;
mod storage;
mod timetable;

use crate::protocol::{ApiError, Code};

pub(crate) const MAINTENANCE_EXEMPTION: &str = "maintenance.exemption";

pub use cancellation::{cancel, recover, recovered_after_exit};
pub(crate) use cancellation::{stop, yield_to_schedule};
pub use control::{control, query};
pub(crate) use definition::bound_profile;
pub use definition::{freeze, ordered_ids};
pub use dispatch::{begin, dispatched, prepared};
pub use model::{
    AppliedProduction, Attempt, Business, BusinessReport, BusinessState, DailyFailure,
    DailyRequest, DailyRound, Definition, FailureKind, FrozenFile, Intent, NavigationFact,
    Occurrence, Phase, PreparationFacts, Source,
};
pub use outcome::{finished, finished_after_exit, preparation_failed};
pub use production::{
    Signal, check_observation_after, intent, production_applied, start_intent, validate_observation,
};
pub(crate) use storage::{account_runs, ack_if_known, active_rows, prior_maintenance_exemption};
pub use storage::{compact, get, identity, paused, rows};
pub(crate) use timetable::due_with_expiry;
pub use timetable::{advance, advance_with_paths, candidates, due, next_after, next_wake};

fn api(code: Code, message: &str) -> ApiError {
    ApiError::new(code, message)
}
fn fault() -> ApiError {
    api(Code::InternalError, "daily durable state unavailable")
}
