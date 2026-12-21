//! Failures a script can act on. Anything else is an ordinary `anyhow` error.
use std::fmt;

/// A failure with a stable name and exit code.
#[derive(Debug)]
pub struct Failure {
    pub kind: Kind,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The arguments do not make sense.
    Usage,
    /// A named version, checkpoint, item or file does not exist.
    NotFound,
    /// A file, object or name breaks the specification.
    Invalid,
    /// Unrecorded changes would be affected.
    Unsaved,
    /// A merge needs decisions.
    Conflict,
    /// Something else changed the same name first. Update and try again.
    Stale,
    /// Another process holds the lock. Try again.
    Busy,
    /// A rule such as a required approval stands in the way.
    Refused,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::NotFound => "not_found",
            Self::Invalid => "invalid",
            Self::Unsaved => "unsaved",
            Self::Conflict => "conflict",
            Self::Stale => "stale",
            Self::Busy => "busy",
            Self::Refused => "refused",
        }
    }
    pub fn code(self) -> i32 {
        match self {
            Self::Usage => 2,
            Self::Conflict => 3,
            Self::Stale | Self::Busy => 4,
            _ => 1,
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Failure {}

/// The failure behind an error, if it has one.
pub fn failure(error: &anyhow::Error) -> Option<&Failure> {
    error.downcast_ref()
}

/// Whether an error is of this kind.
pub fn is(error: &anyhow::Error, kind: Kind) -> bool {
    error.downcast_ref::<Failure>().is_some_and(|f| f.kind == kind)
}

macro_rules! fail {
    ($kind:ident, $($arg:tt)*) => {
        return Err(anyhow::Error::new($crate::error::Failure {
            kind: $crate::error::Kind::$kind,
            message: format!($($arg)*),
        }))
    };
}
macro_rules! need {
    ($test:expr, $kind:ident, $($arg:tt)*) => {
        if $test {
        } else {
            $crate::error::fail!($kind, $($arg)*)
        }
    };
}
pub(crate) use {fail, need};
