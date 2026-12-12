//! Stable, numeric identities for resources and systems.
//!
//! The numbers are supplied by the integrator and are never derived from declaration order.
//! Zero is reserved as an invalid id so that a forgotten default cannot accidentally name a
//! real resource or system. Names live in [`crate::decl::ResourceDecl`] and
//! [`crate::decl::SystemDecl`]; changing a display name does not change the graph's order.

use std::fmt;

/// Stable identity of one authoritative game-world resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceId(u32);

impl ResourceId {
    /// Wraps a stable numeric id. Validation happens in the graph builder.
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the stable numeric value.
    pub const fn get(self) -> u32 {
        self.0
    }

    /// Whether this id was actually supplied (zero is the invalid sentinel).
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

impl fmt::Display for ResourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "resource#{}", self.0)
    }
}

/// Stable identity of one game system/task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SystemId(u32);

impl SystemId {
    /// Wraps a stable numeric id. Validation happens in the graph builder.
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the stable numeric value.
    pub const fn get(self) -> u32 {
        self.0
    }

    /// Whether this id was actually supplied (zero is the invalid sentinel).
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

impl fmt::Display for SystemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "system#{}", self.0)
    }
}
