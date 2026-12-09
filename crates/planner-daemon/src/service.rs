//! Current-user Windows login startup and bound MuMu startup.

#[cfg(windows)]
mod mumu;
#[cfg(windows)]
pub use mumu::launch_bound_mumu;
#[cfg(windows)]
pub mod startup;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Unsettled(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[cfg(windows)]
    #[error(transparent)]
    Runtime(#[from] planner_runtime::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Quote a single argument using the Windows CRT command line grammar.
pub fn quote_argument(value: &str) -> String {
    let mut result = String::from("\"");
    let mut slashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        result.extend(std::iter::repeat_n(
            '\\',
            if ch == '"' { slashes * 2 + 1 } else { slashes },
        ));
        slashes = 0;
        result.push(ch);
    }
    result.extend(std::iter::repeat_n('\\', slashes * 2));
    result.push('"');
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_cannot_escape_argument_boundaries() {
        assert_eq!(quote_argument(""), "\"\"");
        assert_eq!(quote_argument("a b"), "\"a b\"");
        assert_eq!(quote_argument("x\"y"), "\"x\\\"y\"");
        assert_eq!(quote_argument("C:\\foo\\"), "\"C:\\foo\\\\\"");
    }
}
