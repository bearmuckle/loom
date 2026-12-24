//! In-process connection helper methods, split by domain.

use super::*;

mod collaboration;
pub(crate) mod events;
mod filesystem;
mod identity;
pub(crate) mod project;
mod protocol;
mod repository;
mod runs;
mod sessions;
mod tasks;
mod workspaces;
