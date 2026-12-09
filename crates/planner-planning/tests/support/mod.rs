use planner_core::config::{
    Schedule,
    workspace::{DEFAULT_CONFIG, Documents},
};
use std::path::Path;

pub fn scheme(businesses: &str, account_policy: &str) -> Schedule {
    let calendar = "[[planning.schedules]]\nid='daily'\nemulator='fixture'\ntimes=['04:00']\nmembers=[{account='fixture', scheme='run'}]";
    Documents {
        daemon: format!("{DEFAULT_CONFIG}\n{calendar}"),
        accounts: [(
            "fixture".into(),
            format!("name='fixture'\n{account_policy}\n[[schemes]]\nid='run'\ntasks={businesses}"),
        )]
        .into(),
    }
    .compile(Path::new("config.toml"))
    .unwrap()
    .schedules
    .remove(0)
}
